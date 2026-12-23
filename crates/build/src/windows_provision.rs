// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! SHA-256-pinned Windows `x86_64` toolchain and PGO profile provisioner (`v0.7.9.2`).
//!
//! Fetches, verifies (exact byte size + streaming SHA-256), and safely extracts the 5 immutable
//! builder-part archives referenced by pinned ProjectReLink `v0.7.9.2` (`relink-setup.txt`):
//!
//! 1. `llvm-mingw-20261104-ucrt-x86_64.zip` -> `<toolchain_root>/llvm-mingw`
//! 2. `ReLink-python-bd3464ba2b48.zip` -> `<toolchain_root>/python`
//! 3. `ReLink-cpm-9465e0b00eb8.zip` -> `<toolchain_root>/cpm`
//! 4. `ReLink-third_party-c06a60721ab1.zip` -> `<toolchain_root>/third_party`
//! 5. `ReLink-app-76a8278bd4ff.zip` (`ReLink/tools/work/` subtree **only**, skipping
//!    `ReLink.exe` and launcher `.dll`s) -> `<toolchain_root>/work_profile`
//!
//! All archives are pre-flight checked in pure Rust by parsing their ZIP central directory
//! (including ZIP64 EOCD) to reject path traversal (`..`), absolute paths, drive prefixes,
//! control bytes, and Unix symlinks before extraction. Extracted trees are re-walked to reject
//! symlinks and Win32 reparse points before atomic promotion. All `Display` diagnostics are
//! strictly host-path-free (`M10`).

use super::worker::{run_worker, WorkerSpec};
use super::{
    check_existing_ancestors_not_symlink, encode_hex, metadata_is_symlink_or_reparse,
    normalize_absolute_no_parent, open_regular_file, strip_windows_verbatim_prefix, valid_hex,
    BuildError,
};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Pinned ProjectReLink release label matching the immutable builder-part archives.
pub const WINDOWS_PROVISION_VERSION: &str = "v0.7.9.2";

/// Completion stamp filename written under `<toolchain_root>` after all parts verify and extract.
pub const WINDOWS_PROVISION_STAMP_NAME: &str = ".provisioned.v1";

const MAX_LOG_BYTES: u64 = 64 * 1024;
const MAX_STAMP_BYTES: usize = 4096;
const MAX_ZIP_CENTRAL_DIR_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ZIP_ENTRIES: u64 = 500_000;
const MAX_EXTRACTED_DEPTH: usize = 64;
const MAX_EXTRACTED_ENTRIES: usize = 500_000;
const HASH_BUF_BYTES: usize = 64 * 1024;

static NEXT_PROV_SEQ: AtomicU64 = AtomicU64::new(0);

/// Single-line Python safe ZIP subtree extractor used on non-Windows hosts or when an explicit
/// `python_program` is configured. Extracts only regular files under `strip_prefix` while
/// rejecting path traversal, absolute paths, drive letters, and symlinks.
const PYTHON_SAFE_ZIP_EXTRACT: &str = "import os, pathlib, sys, zipfile; zpath, dest, prefix = sys.argv[1], pathlib.Path(sys.argv[2]), sys.argv[3]; dest_r = dest.resolve(); count = 0\nwith zipfile.ZipFile(zpath, 'r') as zf:\n for info in zf.infolist():\n  name = info.filename.replace('\\\\', '/')\n  if not name.startswith(prefix):\n   continue\n  rel = name[len(prefix):]\n  if not rel or rel.endswith('/'):\n   continue\n  mode = (info.external_attr >> 16) & 0o170000\n  if mode == 0o120000:\n   raise SystemExit('symlink entry refused')\n  parts = rel.split('/')\n  if any(p in ('', '.', '..') or ':' in p for p in parts):\n   raise SystemExit('unsafe entry path refused')\n  target = (dest_r.joinpath(*parts)).resolve()\n  if dest_r not in target.parents:\n   raise SystemExit('path escape refused')\n  target.parent.mkdir(parents=True, exist_ok=True)\n  with zf.open(info, 'r') as src, open(target, 'wb') as out:\n   while True:\n    chunk = src.read(65536)\n    if not chunk:\n     break\n    out.write(chunk)\n  count += 1\nif count == 0:\n raise SystemExit('no files matched strip_prefix')";

/// One SHA-256-pinned Windows builder-part ZIP archive and its extraction target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsRelinkPart {
    /// Logical part identifier (for example, `"llvm-mingw"`, `"python"`, `"work_profile"`).
    pub name: Cow<'static, str>,
    /// Exact archive filename cached under `<toolchain_root>/downloads/<filename>`.
    pub filename: Cow<'static, str>,
    /// Immutable HTTPS download URL.
    pub url: Cow<'static, str>,
    /// Exact expected archive size in bytes.
    pub size: u64,
    /// Exact expected lowercase 64-hex SHA-256 digest.
    pub sha256: Cow<'static, str>,
    /// Archive-internal prefix (ending with `/`) to extract and strip; all other entries are skipped.
    pub strip_prefix: Cow<'static, str>,
    /// Direct target subdirectory under `<toolchain_root>` receiving the stripped subtree.
    pub target_subdir: Cow<'static, str>,
}

impl WindowsRelinkPart {
    /// Constructs a compile-time static [`WindowsRelinkPart`] pin.
    pub const fn new_static(
        name: &'static str,
        filename: &'static str,
        url: &'static str,
        size: u64,
        sha256: &'static str,
        strip_prefix: &'static str,
        target_subdir: &'static str,
    ) -> Self {
        Self {
            name: Cow::Borrowed(name),
            filename: Cow::Borrowed(filename),
            url: Cow::Borrowed(url),
            size,
            sha256: Cow::Borrowed(sha256),
            strip_prefix: Cow::Borrowed(strip_prefix),
            target_subdir: Cow::Borrowed(target_subdir),
        }
    }
}

/// Exact immutable builder-part archives pinned to ProjectReLink `v0.7.9.2` (`relink-setup.txt`).
pub const WINDOWS_RELINK_PARTS: [WindowsRelinkPart; 5] = [
    WindowsRelinkPart::new_static(
        "llvm-mingw",
        "llvm-mingw-20261104-ucrt-x86_64.zip",
        "https://github.com/mstorsjo/llvm-mingw/releases/download/20261104/llvm-mingw-20261104-ucrt-x86_64.zip",
        191_037_046,
        "552191b5754c49a5a20723276a6fc56541ea1922c4c50b7b669022333fc1b40f",
        "llvm-mingw-20261104-ucrt-x86_64/",
        "llvm-mingw",
    ),
    WindowsRelinkPart::new_static(
        "python",
        "ReLink-python-bd3464ba2b48.zip",
        "https://github.com/pixl27/ProjectReLink/releases/download/builder-parts/ReLink-python-bd3464ba2b48.zip",
        41_598_358,
        "bd3464ba2b4820b6c80aac326e36bb2056f9010b6e583656f7bdd5476d7e0652",
        "ReLink/tools/python/",
        "python",
    ),
    WindowsRelinkPart::new_static(
        "cpm",
        "ReLink-cpm-9465e0b00eb8.zip",
        "https://github.com/pixl27/ProjectReLink/releases/download/builder-parts/ReLink-cpm-9465e0b00eb8.zip",
        16_980_093,
        "9465e0b00eb8874acb4003aeefc377dd5e60f53ce7ad0b73d7bc7e7987d8b199",
        "ReLink/tools/cpm/",
        "cpm",
    ),
    WindowsRelinkPart::new_static(
        "third_party",
        "ReLink-third_party-c06a60721ab1.zip",
        "https://github.com/pixl27/ProjectReLink/releases/download/builder-parts/ReLink-third_party-c06a60721ab1.zip",
        5_694_113,
        "c06a60721ab122b11cfc5a2bdf7ce7d7b833b3c8297fd40d9cf4b3801e355483",
        "ReLink/tools/third_party/",
        "third_party",
    ),
    WindowsRelinkPart::new_static(
        "work_profile",
        "ReLink-app-76a8278bd4ff.zip",
        "https://github.com/pixl27/ProjectReLink/releases/download/builder-parts/ReLink-app-76a8278bd4ff.zip",
        8_540_936,
        "76a8278bd4ff95e26f0c20b5f021b83bdb24b35d9c7b3f9bad05f8aa50557e0a",
        "ReLink/tools/work/",
        "work_profile",
    ),
];

/// Canonical directory layout produced under `<toolchain_root>` by [`provision_windows_relink_toolchain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsToolchainLayout {
    /// Provisioned toolchain root directory.
    pub root: PathBuf,
    /// Verified archive download cache (`<root>/downloads`).
    pub downloads: PathBuf,
    /// Extracted `llvm-mingw` UCRT `x86_64` toolchain root (`<root>/llvm-mingw`).
    pub llvm_mingw: PathBuf,
    /// Extracted `llvm-mingw` executable bin directory (`<root>/llvm-mingw/bin`).
    pub llvm_mingw_bin: PathBuf,
    /// Extracted portable Python 3 directory (`<root>/python`).
    pub python_dir: PathBuf,
    /// Extracted portable Python 3 executable (`<root>/python/python.exe`).
    pub python_exe: PathBuf,
    /// Extracted `RX_CPM` header & Windows FFmpeg directory (`<root>/cpm`).
    pub cpm_dir: PathBuf,
    /// Extracted `third_party` runtime assets overlay directory (`<root>/third_party`).
    pub third_party_dir: PathBuf,
    /// Extracted PGO `work` profile overlay directory (`<root>/work_profile`).
    pub work_profile_dir: PathBuf,
    /// Completion stamp file (`<root>/.provisioned.v1`).
    pub stamp_path: PathBuf,
}

impl WindowsToolchainLayout {
    /// Computes the canonical [`WindowsToolchainLayout`] paths beneath `root`.
    pub fn from_root(root: impl Into<PathBuf>) -> Self {
        let root = strip_windows_verbatim_prefix(&root.into());
        let llvm_mingw = root.join("llvm-mingw");
        let llvm_mingw_bin = llvm_mingw.join("bin");
        let python_dir = root.join("python");
        let python_exe = python_dir.join("python.exe");
        Self {
            downloads: root.join("downloads"),
            llvm_mingw,
            llvm_mingw_bin,
            python_dir,
            python_exe,
            cpm_dir: root.join("cpm"),
            third_party_dir: root.join("third_party"),
            work_profile_dir: root.join("work_profile"),
            stamp_path: root.join(WINDOWS_PROVISION_STAMP_NAME),
            root,
        }
    }

    /// Returns `true` when `.provisioned.v1` matches [`WINDOWS_RELINK_PARTS`] and every target
    /// subdirectory exists as a real non-symlink directory.
    pub fn is_provisioned(&self) -> bool {
        is_provisioned_for_parts(&self.root, &WINDOWS_RELINK_PARTS)
    }
}

/// Execution options for [`provision_windows_relink_toolchain`].
#[derive(Debug, Clone)]
pub struct WindowsProvisionOptions {
    /// Pinned parts to provision (defaults to [`WINDOWS_RELINK_PARTS`]).
    pub parts: Vec<WindowsRelinkPart>,
    /// Optional local directory containing pre-fetched `.zip` archives for offline provisioning/tests.
    pub local_archive_dir: Option<PathBuf>,
    /// Optional base URL overriding each part's URL as `<base_url_override>/<filename>`.
    pub base_url_override: Option<String>,
    /// Optional explicit `curl` executable path (`System32\curl.exe` on Windows by default).
    pub curl_program: Option<PathBuf>,
    /// Optional explicit `tar` executable path (`System32\tar.exe` on Windows by default).
    pub tar_program: Option<PathBuf>,
    /// Optional explicit Python 3 executable path for safe `zipfile` subtree extraction.
    pub python_program: Option<PathBuf>,
    /// Per-archive download deadline (default: 30 minutes).
    pub download_deadline: Duration,
    /// Per-archive extraction deadline (default: 10 minutes).
    pub extract_deadline: Duration,
    /// When `true`, re-extracts all parts even if `.provisioned.v1` is already up to date.
    pub force_reextract: bool,
}

impl Default for WindowsProvisionOptions {
    /// Returns production defaults using [`WINDOWS_RELINK_PARTS`] with 30-minute download and
    /// 10-minute extract deadlines.
    fn default() -> Self {
        Self {
            parts: WINDOWS_RELINK_PARTS.to_vec(),
            local_archive_dir: None,
            base_url_override: None,
            curl_program: None,
            tar_program: None,
            python_program: None,
            download_deadline: Duration::from_secs(1800),
            extract_deadline: Duration::from_secs(600),
            force_reextract: false,
        }
    }
}

impl WindowsProvisionOptions {
    /// Overrides the part pin list (for deterministic synthetic archive tests).
    pub fn with_parts(mut self, parts: Vec<WindowsRelinkPart>) -> Self {
        self.parts = parts;
        self
    }

    /// Reads archives from `dir/<filename>` instead of invoking `curl`, while still enforcing
    /// exact size and SHA-256 verification.
    pub fn with_local_archive_dir(mut self, dir: PathBuf) -> Self {
        self.local_archive_dir = Some(dir);
        self
    }

    /// Overrides the remote base URL (`<base_url>/<filename>`).
    pub fn with_base_url_override(mut self, base_url: impl Into<String>) -> Self {
        self.base_url_override = Some(base_url.into());
        self
    }

    /// Sets an explicit `curl` executable path.
    pub fn with_curl_program(mut self, program: PathBuf) -> Self {
        self.curl_program = Some(program);
        self
    }

    /// Sets an explicit `tar` executable path (`bsdtar`).
    pub fn with_tar_program(mut self, program: PathBuf) -> Self {
        self.tar_program = Some(program);
        self
    }

    /// Sets an explicit Python 3 executable path for safe `zipfile` extraction.
    pub fn with_python_program(mut self, program: PathBuf) -> Self {
        self.python_program = Some(program);
        self
    }

    /// Forces re-extraction even when `.provisioned.v1` matches.
    pub fn with_force_reextract(mut self, force: bool) -> Self {
        self.force_reextract = force;
        self
    }
}

/// Summary returned by [`provision_windows_relink_toolchain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsProvisionReport {
    /// Canonical layout of the provisioned toolchain root.
    pub layout: WindowsToolchainLayout,
    /// `true` when `.provisioned.v1` and all target directories were already valid and no work ran.
    pub already_provisioned: bool,
    /// Logical names of parts newly downloaded (or copied from `local_archive_dir`).
    pub downloaded_parts: Vec<String>,
    /// Logical names of parts whose cached archive in `downloads/` already matched size + SHA-256.
    pub reused_cached_archives: Vec<String>,
    /// Logical names of parts safely extracted during this run.
    pub extracted_parts: Vec<String>,
}

/// Path-free failure during Windows toolchain and PGO profile provisioning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsProvisionError {
    /// Caller specification or part table is invalid.
    InvalidSpec(&'static str),
    /// A target directory, ancestor, or extracted entry is a symlink, reparse point, or unsafe path.
    UnsafePath(&'static str),
    /// Provisioning was cancelled via the caller callback.
    Cancelled,
    /// A download or extraction worker exceeded its deadline.
    Timeout,
    /// A required host utility (`curl`, `tar`, or `python`) could not be found.
    ToolMissing(&'static str),
    /// Archive download failed.
    DownloadFailed {
        /// Logical part name.
        part: String,
        /// Exit code when failure came from a subprocess.
        status: Option<i32>,
        /// Host-path-redacted diagnostic summary.
        detail: String,
    },
    /// Archive byte length did not match the pinned size.
    SizeMismatch {
        /// Logical part name.
        part: String,
        /// Pinned byte size.
        expected: u64,
        /// Observed byte size.
        actual: u64,
    },
    /// Archive SHA-256 digest did not match the pinned hash.
    DigestMismatch {
        /// Logical part name.
        part: String,
    },
    /// Archive extraction failed.
    ExtractFailed {
        /// Logical part name.
        part: String,
        /// Host-path-redacted diagnostic summary.
        detail: String,
    },
    /// Archive central directory contained an unsafe entry (traversal, drive path, or symlink).
    UnsafeArchiveEntry {
        /// Logical part name.
        part: String,
        /// Static safety reason.
        detail: &'static str,
    },
    /// Filesystem I/O failure with path-free context.
    Io(String),
}

impl fmt::Display for WindowsProvisionError {
    /// Formats a strictly host-path-free diagnostic (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(msg) => write!(f, "invalid Windows provision spec: {msg}"),
            Self::UnsafePath(msg) => write!(f, "unsafe Windows provision path: {msg}"),
            Self::Cancelled => f.write_str("Windows toolchain provisioning cancelled"),
            Self::Timeout => f.write_str("Windows toolchain provisioning timed out"),
            Self::ToolMissing(tool) => {
                write!(f, "required provisioning tool was not found: {tool}")
            }
            Self::DownloadFailed {
                part,
                status,
                detail,
            } => write!(
                f,
                "failed downloading Windows toolchain part '{part}' ({status:?}): {detail}"
            ),
            Self::SizeMismatch {
                part,
                expected,
                actual,
            } => write!(
                f,
                "Windows toolchain part '{part}' size mismatch: expected {expected} bytes, got {actual}"
            ),
            Self::DigestMismatch { part } => {
                write!(f, "Windows toolchain part '{part}' SHA-256 digest mismatch")
            }
            Self::ExtractFailed { part, detail } => {
                write!(
                    f,
                    "failed extracting Windows toolchain part '{part}': {detail}"
                )
            }
            Self::UnsafeArchiveEntry { part, detail } => {
                write!(
                    f,
                    "unsafe archive entry rejected in Windows toolchain part '{part}': {detail}"
                )
            }
            Self::Io(msg) => write!(f, "Windows toolchain provisioning I/O error: {msg}"),
        }
    }
}

impl std::error::Error for WindowsProvisionError {}

/// Provision the SHA-256-pinned Windows `x86_64` toolchain, `RX_CPM` headers/FFmpeg,
/// `third_party` runtime assets, and PGO `work_profile` under `toolchain_root`.
pub fn provision_windows_relink_toolchain(
    toolchain_root: &Path,
    options: &WindowsProvisionOptions,
    on_progress: &mut dyn FnMut(&str),
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<WindowsProvisionReport, WindowsProvisionError> {
    if cancelled() {
        return Err(WindowsProvisionError::Cancelled);
    }

    let root = normalize_absolute_no_parent(
        toolchain_root,
        "toolchain_root must be an absolute path without '..'",
    )
    .map_err(|_| {
        WindowsProvisionError::InvalidSpec("toolchain_root must be an absolute path without '..'")
    })?;
    if root.parent().is_none() {
        return Err(WindowsProvisionError::InvalidSpec(
            "toolchain_root must not be a filesystem root",
        ));
    }
    check_existing_ancestors_not_symlink(
        &root,
        "toolchain_root and its ancestors must not be symlinks or reparse points",
    )
    .map_err(|_| {
        WindowsProvisionError::UnsafePath(
            "toolchain_root or an ancestor is a symlink or reparse point",
        )
    })?;

    validate_options(options)?;

    let layout = WindowsToolchainLayout::from_root(&root);
    if !options.force_reextract && is_provisioned_for_parts(&root, &options.parts) {
        on_progress("Windows toolchain already provisioned and verified.");
        return Ok(WindowsProvisionReport {
            layout,
            already_provisioned: true,
            downloaded_parts: Vec::new(),
            reused_cached_archives: Vec::new(),
            extracted_parts: Vec::new(),
        });
    }

    ensure_real_dir_tree(&root)?;
    ensure_real_dir_tree(&layout.downloads)?;

    // Remove any stale completion stamp while modifying the toolchain root.
    if let Ok(meta) = fs::symlink_metadata(&layout.stamp_path) {
        if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
            return Err(WindowsProvisionError::UnsafePath(
                "provision stamp path is not a regular file",
            ));
        }
        fs::remove_file(&layout.stamp_path).map_err(|e| io_err("remove stale stamp", e))?;
    }

    let mut downloaded_parts = Vec::new();
    let mut reused_cached_archives = Vec::new();
    let mut extracted_parts = Vec::new();

    for part in &options.parts {
        if cancelled() {
            return Err(WindowsProvisionError::Cancelled);
        }

        let archive_path = layout.downloads.join(part.filename.as_ref());
        if verify_existing_archive(&archive_path, part.size, &part.sha256)? {
            on_progress(&format!(
                "Reusing verified cached archive for '{}'.",
                part.name
            ));
            reused_cached_archives.push(part.name.to_string());
        } else {
            on_progress(&format!(
                "Fetching Windows toolchain part '{}'...",
                part.name
            ));
            fetch_and_verify_part(part, &layout.downloads, &archive_path, options, cancelled)?;
            downloaded_parts.push(part.name.to_string());
        }

        if cancelled() {
            return Err(WindowsProvisionError::Cancelled);
        }

        on_progress(&format!(
            "Verifying and extracting Windows toolchain part '{}'...",
            part.name
        ));
        validate_zip_central_directory(&archive_path, part)?;
        extract_part_safely(&root, &archive_path, part, options, cancelled)?;
        extracted_parts.push(part.name.to_string());
    }

    if cancelled() {
        return Err(WindowsProvisionError::Cancelled);
    }

    write_stamp_atomically(&root, &layout.stamp_path, &options.parts)?;
    on_progress("Windows toolchain provisioning complete.");

    Ok(WindowsProvisionReport {
        layout,
        already_provisioned: false,
        downloaded_parts,
        reused_cached_archives,
        extracted_parts,
    })
}

fn io_err(context: &'static str, error: io::Error) -> WindowsProvisionError {
    WindowsProvisionError::Io(format!("{context}: {}", error.kind()))
}

fn next_seq() -> u64 {
    NEXT_PROV_SEQ.fetch_add(1, Ordering::Relaxed)
}

fn validate_options(options: &WindowsProvisionOptions) -> Result<(), WindowsProvisionError> {
    if options.parts.is_empty() {
        return Err(WindowsProvisionError::InvalidSpec(
            "parts list must not be empty",
        ));
    }
    if options.download_deadline.is_zero() || options.extract_deadline.is_zero() {
        return Err(WindowsProvisionError::InvalidSpec(
            "deadlines must be positive",
        ));
    }
    if let Some(dir) = &options.local_archive_dir {
        let norm = normalize_absolute_no_parent(
            dir,
            "local_archive_dir must be an absolute path without '..'",
        )
        .map_err(|_| {
            WindowsProvisionError::InvalidSpec(
                "local_archive_dir must be an absolute path without '..'",
            )
        })?;
        check_existing_ancestors_not_symlink(
            &norm,
            "local_archive_dir must not traverse symlinks or reparse points",
        )
        .map_err(|_| {
            WindowsProvisionError::UnsafePath(
                "local_archive_dir or an ancestor is a symlink or reparse point",
            )
        })?;
    }
    if let Some(base) = &options.base_url_override {
        if !(base.starts_with("https://")
            || base.starts_with("http://")
            || base.starts_with("file://"))
            || base.bytes().any(|b| b.is_ascii_control() || b == b' ')
        {
            return Err(WindowsProvisionError::InvalidSpec(
                "base_url_override must be a valid http(s):// or file:// URL without whitespace",
            ));
        }
    }
    for (opt_path, label) in [
        (&options.curl_program, "curl_program"),
        (&options.tar_program, "tar_program"),
        (&options.python_program, "python_program"),
    ] {
        if let Some(path) = opt_path {
            let norm = normalize_absolute_no_parent(
                path,
                "explicit tool program must be an absolute path without '..'",
            )
            .map_err(|_| {
                WindowsProvisionError::InvalidSpec(match label {
                    "curl_program" => "curl_program must be an absolute path without '..'",
                    "tar_program" => "tar_program must be an absolute path without '..'",
                    _ => "python_program must be an absolute path without '..'",
                })
            })?;
            check_existing_ancestors_not_symlink(
                &norm,
                "tool program path must not traverse symlinks or reparse points",
            )
            .map_err(|_| {
                WindowsProvisionError::UnsafePath(
                    "tool program path traverses a symlink or reparse point",
                )
            })?;
        }
    }

    for part in &options.parts {
        if !is_safe_single_segment(&part.name) {
            return Err(WindowsProvisionError::InvalidSpec(
                "part name must be a plain identifier",
            ));
        }
        if !is_safe_single_segment(&part.filename) {
            return Err(WindowsProvisionError::InvalidSpec(
                "part filename must be a plain single-segment filename",
            ));
        }
        if !is_safe_single_segment(&part.target_subdir) {
            return Err(WindowsProvisionError::InvalidSpec(
                "part target_subdir must be a plain single-segment directory name",
            ));
        }
        if part.size == 0 {
            return Err(WindowsProvisionError::InvalidSpec(
                "part size must be greater than zero",
            ));
        }
        if !valid_hex(&part.sha256, 64) {
            return Err(WindowsProvisionError::InvalidSpec(
                "part sha256 must be 64 lowercase hex digits",
            ));
        }
        if !is_safe_strip_prefix(&part.strip_prefix) {
            return Err(WindowsProvisionError::InvalidSpec(
                "part strip_prefix must be a safe relative prefix ending with '/'",
            ));
        }
        if options.local_archive_dir.is_none()
            && options.base_url_override.is_none()
            && !(part.url.starts_with("https://")
                || part.url.starts_with("http://")
                || part.url.starts_with("file://"))
        {
            return Err(WindowsProvisionError::InvalidSpec(
                "part url must use https://, http://, or file://",
            ));
        }
    }
    Ok(())
}

fn is_safe_single_segment(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && !s.contains(['/', '\\', ':', '\0', '\r', '\n'])
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_safe_strip_prefix(prefix: &str) -> bool {
    let Some(trimmed) = prefix.strip_suffix('/') else {
        return false;
    };
    if trimmed.is_empty() || trimmed.contains(['\\', ':', '\0', '\r', '\n']) {
        return false;
    }
    trimmed
        .split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn render_stamp(parts: &[WindowsRelinkPart]) -> String {
    let mut out = format!("format_version=1\nrelink_version={WINDOWS_PROVISION_VERSION}\n");
    for part in parts {
        out.push_str(&format!(
            "part={}:{}:{}\n",
            part.name, part.size, part.sha256
        ));
    }
    out
}

fn is_provisioned_for_parts(root: &Path, parts: &[WindowsRelinkPart]) -> bool {
    let stamp_path = root.join(WINDOWS_PROVISION_STAMP_NAME);
    let Ok(file) = open_regular_file(&stamp_path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if meta.len() > MAX_STAMP_BYTES as u64 {
        return false;
    }
    let mut bytes = Vec::new();
    if file
        .take((MAX_STAMP_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return false;
    }
    let expected = render_stamp(parts);
    if bytes != expected.as_bytes() {
        return false;
    }
    for part in parts {
        let dir = root.join(part.target_subdir.as_ref());
        match fs::symlink_metadata(&dir) {
            Ok(meta) if !metadata_is_symlink_or_reparse(&meta) && meta.file_type().is_dir() => {}
            _ => return false,
        }
    }
    true
}

fn ensure_real_dir_tree(path: &Path) -> Result<(), WindowsProvisionError> {
    let mut cursor = PathBuf::new();
    for component in path.components() {
        cursor.push(component.as_os_str());
        if matches!(component, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                    return Err(WindowsProvisionError::UnsafePath(
                        "directory tree component is a symlink, reparse point, or non-directory",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&cursor).map_err(|e| io_err("create directory", e))?;
                let meta = fs::symlink_metadata(&cursor)
                    .map_err(|e| io_err("verify created directory", e))?;
                if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                    return Err(WindowsProvisionError::UnsafePath(
                        "created directory resolved to a symlink or reparse point",
                    ));
                }
            }
            Err(err) => return Err(io_err("inspect directory tree", err)),
        }
    }
    Ok(())
}

fn verify_existing_archive(
    archive_path: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<bool, WindowsProvisionError> {
    let meta = match fs::symlink_metadata(archive_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(io_err("inspect cached archive", err)),
    };
    if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
        return Err(WindowsProvisionError::UnsafePath(
            "cached archive path is a symlink, reparse point, or non-file",
        ));
    }
    if meta.len() != expected_size {
        return Ok(false);
    }
    let (actual_size, actual_sha) = stream_size_and_sha256(archive_path)?;
    Ok(actual_size == expected_size && actual_sha == expected_sha256)
}

fn stream_size_and_sha256(path: &Path) -> Result<(u64, String), WindowsProvisionError> {
    let mut file = open_regular_file(path).map_err(|e| io_err("open archive for hashing", e))?;
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    let mut buf = vec![0_u8; HASH_BUF_BYTES];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| io_err("read archive for hashing", e))?;
        if read == 0 {
            break;
        }
        size += read as u64;
        hasher.update(&buf[..read]);
    }
    Ok((size, encode_hex(&hasher.finalize())))
}

fn fetch_and_verify_part(
    part: &WindowsRelinkPart,
    downloads_dir: &Path,
    dest_path: &Path,
    options: &WindowsProvisionOptions,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<(), WindowsProvisionError> {
    let seq = next_seq();
    let tmp_path = downloads_dir.join(format!(
        "{}.part-{}-{seq}",
        part.filename,
        std::process::id()
    ));

    let fetch_res = if let Some(local_dir) = &options.local_archive_dir {
        let src = local_dir.join(part.filename.as_ref());
        let mut src_file =
            open_regular_file(&src).map_err(|e| WindowsProvisionError::DownloadFailed {
                part: part.name.to_string(),
                status: None,
                detail: format!("local archive unavailable: {}", e.kind()),
            })?;
        let mut dst_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| io_err("create temporary archive", e))?;
        io::copy(&mut src_file, &mut dst_file)
            .and_then(|_| dst_file.sync_all())
            .map_err(|e| io_err("copy local archive", e))
    } else {
        download_with_curl(part, downloads_dir, &tmp_path, options, cancelled)
    };

    if let Err(err) = fetch_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    let (actual_size, actual_sha) = match stream_size_and_sha256(&tmp_path) {
        Ok(res) => res,
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
    };
    if actual_size != part.size {
        let _ = fs::remove_file(&tmp_path);
        return Err(WindowsProvisionError::SizeMismatch {
            part: part.name.to_string(),
            expected: part.size,
            actual: actual_size,
        });
    }
    if actual_sha != part.sha256.as_ref() {
        let _ = fs::remove_file(&tmp_path);
        return Err(WindowsProvisionError::DigestMismatch {
            part: part.name.to_string(),
        });
    }

    if let Ok(meta) = fs::symlink_metadata(dest_path) {
        if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
            let _ = fs::remove_file(&tmp_path);
            return Err(WindowsProvisionError::UnsafePath(
                "destination archive path is not a regular file",
            ));
        }
        let _ = fs::remove_file(dest_path);
    }
    if let Err(err) = fs::rename(&tmp_path, dest_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(io_err("promote verified archive", err));
    }
    Ok(())
}

fn download_with_curl(
    part: &WindowsRelinkPart,
    downloads_dir: &Path,
    tmp_path: &Path,
    options: &WindowsProvisionOptions,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<(), WindowsProvisionError> {
    let curl = resolve_curl_program(options)?;
    let url = match &options.base_url_override {
        Some(base) => format!("{}/{}", base.trim_end_matches('/'), part.filename),
        None => part.url.to_string(),
    };
    let log_path = downloads_dir.join(format!(
        ".curl-{}-{}-{}.log",
        part.name,
        std::process::id(),
        next_seq()
    ));
    let env = minimal_system_env();
    let worker = WorkerSpec {
        program: curl,
        args: vec![
            "-fsSL".into(),
            "--retry".into(),
            "3".into(),
            "--output".into(),
            strip_windows_verbatim_prefix(tmp_path).into_os_string(),
            "--".into(),
            url.into(),
        ],
        current_dir: strip_windows_verbatim_prefix(downloads_dir),
        clear_env: true,
        env,
        deadline: options.download_deadline,
        log_path: log_path.clone(),
        max_log_bytes: MAX_LOG_BYTES,
        observer: None,
    };
    let mut check_cancel = || cancelled();
    let result = run_worker(&worker, &mut check_cancel);
    let _ = fs::remove_file(&log_path);
    match result {
        Ok(report) if report.status.success() => Ok(()),
        Ok(report) => Err(WindowsProvisionError::DownloadFailed {
            part: part.name.to_string(),
            status: report.status.code(),
            detail: redact_paths(&report.diagnostics),
        }),
        Err(BuildError::Cancelled) => Err(WindowsProvisionError::Cancelled),
        Err(BuildError::SharedLibraryWorkerTimeout) => Err(WindowsProvisionError::Timeout),
        Err(err) => Err(WindowsProvisionError::DownloadFailed {
            part: part.name.to_string(),
            status: None,
            detail: redact_paths(&err.to_string()),
        }),
    }
}

fn resolve_curl_program(
    options: &WindowsProvisionOptions,
) -> Result<PathBuf, WindowsProvisionError> {
    if let Some(explicit) = &options.curl_program {
        if is_regular_non_symlink_file(explicit) {
            return Ok(strip_windows_verbatim_prefix(explicit));
        }
        return Err(WindowsProvisionError::ToolMissing("curl"));
    }
    #[cfg(windows)]
    {
        if let Some(sysroot) =
            std::env::var_os("SystemRoot").or_else(|| std::env::var_os("SYSTEMROOT"))
        {
            let sys32_curl = PathBuf::from(sysroot).join("System32").join("curl.exe");
            if is_regular_non_symlink_file(&sys32_curl) {
                return Ok(strip_windows_verbatim_prefix(&sys32_curl));
            }
        }
        if let Some(found) = find_on_path(&["curl.exe", "curl"]) {
            return Ok(found);
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(found) = find_on_path(&["curl"]) {
            return Ok(found);
        }
    }
    Err(WindowsProvisionError::ToolMissing("curl"))
}

#[cfg(windows)]
fn resolve_tar_program(
    options: &WindowsProvisionOptions,
) -> Result<PathBuf, WindowsProvisionError> {
    if let Some(explicit) = &options.tar_program {
        if is_regular_non_symlink_file(explicit) {
            return Ok(strip_windows_verbatim_prefix(explicit));
        }
        return Err(WindowsProvisionError::ToolMissing("tar"));
    }
    if let Some(sysroot) = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("SYSTEMROOT"))
    {
        let sys32_tar = PathBuf::from(sysroot).join("System32").join("tar.exe");
        if is_regular_non_symlink_file(&sys32_tar) {
            return Ok(strip_windows_verbatim_prefix(&sys32_tar));
        }
    }
    if let Some(found) = find_on_path(&["tar.exe", "bsdtar.exe"]) {
        return Ok(found);
    }
    Err(WindowsProvisionError::ToolMissing("tar"))
}

fn resolve_python_program(
    options: &WindowsProvisionOptions,
) -> Result<PathBuf, WindowsProvisionError> {
    if let Some(explicit) = &options.python_program {
        if is_regular_non_symlink_file(explicit) {
            return Ok(strip_windows_verbatim_prefix(explicit));
        }
        return Err(WindowsProvisionError::ToolMissing("python"));
    }
    #[cfg(windows)]
    let names = ["python.exe", "python3.exe", "python", "python3"];
    #[cfg(not(windows))]
    let names = ["python3", "python"];
    if let Some(found) = find_on_path(&names) {
        return Ok(found);
    }
    Err(WindowsProvisionError::ToolMissing("python"))
}

fn find_on_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                if let Ok(canon) = fs::canonicalize(&cand) {
                    if is_regular_non_symlink_file(&canon) {
                        return Some(strip_windows_verbatim_prefix(&canon));
                    }
                }
            }
        }
    }
    None
}

fn is_regular_non_symlink_file(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => !metadata_is_symlink_or_reparse(&meta) && meta.file_type().is_file(),
        Err(_) => false,
    }
}

fn minimal_system_env() -> Vec<(OsString, OsString)> {
    let mut env = Vec::new();
    #[cfg(windows)]
    {
        if let Some(sysroot) =
            std::env::var_os("SystemRoot").or_else(|| std::env::var_os("SYSTEMROOT"))
        {
            if !sysroot
                .as_encoded_bytes()
                .iter()
                .any(|b| matches!(b, 0 | b'\r' | b'\n'))
            {
                let sys32 = PathBuf::from(&sysroot).join("System32");
                env.push(("SystemRoot".into(), sysroot.clone()));
                env.push(("SYSTEMROOT".into(), sysroot));
                env.push(("PATH".into(), sys32.into_os_string()));
            }
        }
        if let Some(comspec) = std::env::var_os("COMSPEC").or_else(|| std::env::var_os("ComSpec")) {
            if !comspec
                .as_encoded_bytes()
                .iter()
                .any(|b| matches!(b, 0 | b'\r' | b'\n'))
            {
                env.push(("COMSPEC".into(), comspec));
            }
        }
    }
    #[cfg(not(windows))]
    {
        env.push(("PATH".into(), "/usr/bin:/bin".into()));
    }
    env
}

/// Pure-Rust ZIP (and ZIP64) central directory pre-flight validator.
/// Rejects path traversal (`..`), absolute paths, Windows drive letters, NUL/CR/LF bytes,
/// Unix symlinks inside the target `strip_prefix`, and archives with zero matching regular files.
fn validate_zip_central_directory(
    archive_path: &Path,
    part: &WindowsRelinkPart,
) -> Result<(), WindowsProvisionError> {
    let bad = |detail: &'static str| WindowsProvisionError::UnsafeArchiveEntry {
        part: part.name.to_string(),
        detail,
    };

    let mut file = open_regular_file(archive_path).map_err(|e| io_err("open zip archive", e))?;
    let file_len = file
        .metadata()
        .map_err(|e| io_err("stat zip archive", e))?
        .len();
    if file_len < 22 {
        return Err(bad("archive is smaller than ZIP end-of-central-directory"));
    }

    let tail_len = file_len.min(65_557);
    let tail_start = file_len - tail_len;
    file.seek(SeekFrom::Start(tail_start))
        .map_err(|e| io_err("seek zip tail", e))?;
    let mut tail = vec![0_u8; tail_len as usize];
    file.read_exact(&mut tail)
        .map_err(|e| io_err("read zip tail", e))?;

    const EOCD_SIG: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
    let mut eocd_rel = None;
    for pos in (0..=tail.len().saturating_sub(22)).rev() {
        if tail[pos..pos + 4] == EOCD_SIG {
            let comment_len = u16::from_le_bytes([tail[pos + 20], tail[pos + 21]]) as usize;
            if pos + 22 + comment_len == tail.len() {
                eocd_rel = Some(pos);
                break;
            }
        }
    }
    let eocd_pos = eocd_rel.ok_or_else(|| bad("ZIP end-of-central-directory signature missing"))?;
    let eocd_abs = tail_start + eocd_pos as u64;

    let mut total_entries = u16::from_le_bytes([tail[eocd_pos + 10], tail[eocd_pos + 11]]) as u64;
    let mut cd_size = u32::from_le_bytes([
        tail[eocd_pos + 12],
        tail[eocd_pos + 13],
        tail[eocd_pos + 14],
        tail[eocd_pos + 15],
    ]) as u64;
    let mut cd_offset = u32::from_le_bytes([
        tail[eocd_pos + 16],
        tail[eocd_pos + 17],
        tail[eocd_pos + 18],
        tail[eocd_pos + 19],
    ]) as u64;

    if total_entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
        if eocd_abs < 20 {
            return Err(bad("ZIP64 locator is out of bounds"));
        }
        let mut loc = [0_u8; 20];
        file.seek(SeekFrom::Start(eocd_abs - 20))
            .map_err(|e| io_err("seek zip64 locator", e))?;
        file.read_exact(&mut loc)
            .map_err(|e| io_err("read zip64 locator", e))?;
        if loc[0..4] != [0x50, 0x4b, 0x06, 0x07] {
            return Err(bad("ZIP64 end-of-central-directory locator missing"));
        }
        let z64_offset = u64::from_le_bytes([
            loc[8], loc[9], loc[10], loc[11], loc[12], loc[13], loc[14], loc[15],
        ]);
        if z64_offset.checked_add(56).is_none_or(|end| end > file_len) {
            return Err(bad("ZIP64 end-of-central-directory out of bounds"));
        }
        let mut z64 = [0_u8; 56];
        file.seek(SeekFrom::Start(z64_offset))
            .map_err(|e| io_err("seek zip64 eocd", e))?;
        file.read_exact(&mut z64)
            .map_err(|e| io_err("read zip64 eocd", e))?;
        if z64[0..4] != [0x50, 0x4b, 0x06, 0x06] {
            return Err(bad("ZIP64 end-of-central-directory signature missing"));
        }
        total_entries = u64::from_le_bytes(z64[32..40].try_into().unwrap());
        cd_size = u64::from_le_bytes(z64[40..48].try_into().unwrap());
        cd_offset = u64::from_le_bytes(z64[48..56].try_into().unwrap());
    }

    if total_entries > MAX_ZIP_ENTRIES
        || cd_size > MAX_ZIP_CENTRAL_DIR_BYTES
        || cd_offset
            .checked_add(cd_size)
            .is_none_or(|end| end > file_len)
    {
        return Err(bad(
            "ZIP central directory size or entry count out of bounds",
        ));
    }

    file.seek(SeekFrom::Start(cd_offset))
        .map_err(|e| io_err("seek zip central directory", e))?;
    let mut cd = vec![0_u8; cd_size as usize];
    file.read_exact(&mut cd)
        .map_err(|e| io_err("read zip central directory", e))?;

    let prefix = part.strip_prefix.as_ref();
    let mut pos = 0_usize;
    let mut matched_files = 0_u64;
    let mut seen_entries = 0_u64;

    while pos < cd.len() {
        if pos + 46 > cd.len() || cd[pos..pos + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return Err(bad("ZIP central directory header is corrupt"));
        }
        let version_made_by = u16::from_le_bytes([cd[pos + 4], cd[pos + 5]]);
        let name_len = u16::from_le_bytes([cd[pos + 28], cd[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([cd[pos + 30], cd[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([cd[pos + 32], cd[pos + 33]]) as usize;
        let external_attr =
            u32::from_le_bytes([cd[pos + 38], cd[pos + 39], cd[pos + 40], cd[pos + 41]]);
        let next = pos
            .checked_add(46)
            .and_then(|v| v.checked_add(name_len))
            .and_then(|v| v.checked_add(extra_len))
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| bad("ZIP central directory header overflow"))?;
        if next > cd.len() {
            return Err(bad("ZIP central directory entry is truncated"));
        }
        let name_bytes = &cd[pos + 46..pos + 46 + name_len];
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| bad("ZIP entry filename is not valid UTF-8"))?;
        if name.is_empty() || name.bytes().any(|b| matches!(b, 0 | b'\r' | b'\n')) {
            return Err(bad("ZIP entry filename contains control bytes"));
        }
        if name.starts_with('/') || name.starts_with('\\') {
            return Err(bad("ZIP entry has an absolute path"));
        }
        let normalized = name.replace('\\', "/");
        for seg in normalized.split('/') {
            if seg == ".." {
                return Err(bad("ZIP entry contains parent traversal '..'"));
            }
            if seg.contains(':') {
                return Err(bad("ZIP entry contains drive or colon prefix"));
            }
        }
        if let Some(rel) = normalized.strip_prefix(prefix) {
            let unix_mode = (external_attr >> 16) & 0o170000;
            if unix_mode == 0o120000 {
                return Err(bad("ZIP entry under strip_prefix is a symbolic link"));
            }
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            if matches!(version_made_by >> 8, 0 | 10 | 11 | 14)
                && (external_attr & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            {
                return Err(bad("ZIP entry under strip_prefix is a reparse point"));
            }
            if !rel.is_empty() && !rel.ends_with('/') {
                matched_files += 1;
            }
        }
        seen_entries += 1;
        if seen_entries > MAX_ZIP_ENTRIES {
            return Err(bad("ZIP entry count exceeds bound"));
        }
        pos = next;
    }

    if matched_files == 0 {
        return Err(bad("archive contained no regular files under strip_prefix"));
    }
    Ok(())
}

fn extract_part_safely(
    root: &Path,
    archive_path: &Path,
    part: &WindowsRelinkPart,
    options: &WindowsProvisionOptions,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<(), WindowsProvisionError> {
    let seq = next_seq();
    let staging = root.join(format!(
        ".staging-{}-{}-{seq}",
        part.name,
        std::process::id()
    ));
    ensure_real_dir_tree(&staging)?;

    let outcome = (|| -> Result<(), WindowsProvisionError> {
        let extracted_subtree =
            run_safe_extractor(&staging, archive_path, part, options, cancelled)?;
        verify_extracted_tree(&extracted_subtree, part)?;

        let target_dir = root.join(part.target_subdir.as_ref());
        let backup_dir = root.join(format!(".old-{}-{}-{seq}", part.name, std::process::id()));
        let mut had_old = false;

        match fs::symlink_metadata(&target_dir) {
            Ok(meta) => {
                if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                    return Err(WindowsProvisionError::UnsafePath(
                        "target toolchain subdirectory is a symlink, reparse point, or non-directory",
                    ));
                }
                fs::rename(&target_dir, &backup_dir)
                    .map_err(|e| io_err("move existing toolchain dir aside", e))?;
                had_old = true;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(io_err("inspect target toolchain dir", err)),
        }

        if let Err(err) = fs::rename(&extracted_subtree, &target_dir) {
            if had_old {
                let _ = fs::rename(&backup_dir, &target_dir);
            }
            return Err(io_err("promote extracted toolchain dir", err));
        }

        if had_old {
            remove_dir_all_clearing_readonly(&backup_dir);
        }
        Ok(())
    })();

    remove_dir_all_clearing_readonly(&staging);
    outcome
}

fn clear_readonly(path: &Path, meta: &fs::Metadata) {
    let mut perms = meta.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = perms.mode();
        if mode & 0o200 == 0 {
            perms.set_mode(mode | 0o200);
            let _ = fs::set_permissions(path, perms);
        }
    }
    #[cfg(not(unix))]
    #[allow(clippy::permissions_set_readonly_false)]
    {
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn remove_dir_all_clearing_readonly(dir: &Path) {
    let Ok(root_meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if metadata_is_symlink_or_reparse(&root_meta) || !root_meta.file_type().is_dir() {
        return;
    }
    let mut stack = vec![(dir.to_path_buf(), 0_usize)];
    let mut seen = 0_usize;
    while let Some((cur, depth)) = stack.pop() {
        if depth > MAX_EXTRACTED_DEPTH {
            break;
        }
        if let Ok(meta) = fs::symlink_metadata(&cur) {
            if !metadata_is_symlink_or_reparse(&meta) && meta.permissions().readonly() {
                clear_readonly(&cur, &meta);
            }
        }
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_EXTRACTED_ENTRIES {
                break;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata_is_symlink_or_reparse(&meta) {
                continue;
            }
            if meta.permissions().readonly() {
                clear_readonly(&path, &meta);
            }
            if meta.file_type().is_dir() {
                stack.push((path, depth + 1));
            }
        }
    }
    let _ = fs::remove_dir_all(dir);
}

fn run_safe_extractor(
    staging: &Path,
    archive_path: &Path,
    part: &WindowsRelinkPart,
    options: &WindowsProvisionOptions,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<PathBuf, WindowsProvisionError> {
    let log_path = staging.join(".extract.log");
    let use_python = cfg!(not(windows)) || options.python_program.is_some();

    let (worker, result_dir) = if use_python {
        let python = resolve_python_program(options)?;
        let out_dir = staging.join("out");
        ensure_real_dir_tree(&out_dir)?;
        let spec = WorkerSpec {
            program: python,
            args: vec![
                "-I".into(),
                "-c".into(),
                PYTHON_SAFE_ZIP_EXTRACT.into(),
                strip_windows_verbatim_prefix(archive_path).into_os_string(),
                strip_windows_verbatim_prefix(&out_dir).into_os_string(),
                part.strip_prefix.as_ref().into(),
            ],
            current_dir: strip_windows_verbatim_prefix(staging),
            clear_env: true,
            env: minimal_system_env(),
            deadline: options.extract_deadline,
            log_path: log_path.clone(),
            max_log_bytes: MAX_LOG_BYTES,
            observer: None,
        };
        (spec, out_dir)
    } else {
        #[cfg(windows)]
        {
            let tar = resolve_tar_program(options)?;
            let raw_dir = staging.join("raw");
            ensure_real_dir_tree(&raw_dir)?;
            let prefix_trimmed = part.strip_prefix.trim_end_matches('/');
            let spec = WorkerSpec {
                program: tar,
                args: vec![
                    "-xf".into(),
                    strip_windows_verbatim_prefix(archive_path).into_os_string(),
                    "-C".into(),
                    strip_windows_verbatim_prefix(&raw_dir).into_os_string(),
                    prefix_trimmed.into(),
                ],
                current_dir: strip_windows_verbatim_prefix(staging),
                clear_env: true,
                env: minimal_system_env(),
                deadline: options.extract_deadline,
                log_path: log_path.clone(),
                max_log_bytes: MAX_LOG_BYTES,
                observer: None,
            };
            let mut sub = raw_dir;
            for seg in prefix_trimmed.split('/') {
                sub.push(seg);
            }
            (spec, sub)
        }
        #[cfg(not(windows))]
        {
            unreachable!("non-Windows always uses Python safe extractor")
        }
    };

    let mut check_cancel = || cancelled();
    let res = run_worker(&worker, &mut check_cancel);
    let _ = fs::remove_file(&log_path);
    match res {
        Ok(report) if report.status.success() => Ok(result_dir),
        Ok(report) => Err(WindowsProvisionError::ExtractFailed {
            part: part.name.to_string(),
            detail: redact_paths(&report.diagnostics),
        }),
        Err(BuildError::Cancelled) => Err(WindowsProvisionError::Cancelled),
        Err(BuildError::SharedLibraryWorkerTimeout) => Err(WindowsProvisionError::Timeout),
        Err(err) => Err(WindowsProvisionError::ExtractFailed {
            part: part.name.to_string(),
            detail: redact_paths(&err.to_string()),
        }),
    }
}

fn verify_extracted_tree(
    subtree: &Path,
    part: &WindowsRelinkPart,
) -> Result<(), WindowsProvisionError> {
    let meta = fs::symlink_metadata(subtree).map_err(|_| WindowsProvisionError::ExtractFailed {
        part: part.name.to_string(),
        detail: "expected strip_prefix directory was not produced".to_owned(),
    })?;
    if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return Err(WindowsProvisionError::UnsafeArchiveEntry {
            part: part.name.to_string(),
            detail: "extracted root is not a real directory",
        });
    }

    let mut stack = vec![(subtree.to_path_buf(), 0_usize)];
    let mut entries = 0_usize;
    let mut files = 0_usize;
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_EXTRACTED_DEPTH {
            return Err(WindowsProvisionError::UnsafeArchiveEntry {
                part: part.name.to_string(),
                detail: "extracted directory nesting exceeds bound",
            });
        }
        for entry in fs::read_dir(&dir).map_err(|e| io_err("read extracted directory", e))? {
            let entry = entry.map_err(|e| io_err("read extracted entry", e))?;
            entries += 1;
            if entries > MAX_EXTRACTED_ENTRIES {
                return Err(WindowsProvisionError::UnsafeArchiveEntry {
                    part: part.name.to_string(),
                    detail: "extracted entry count exceeds bound",
                });
            }
            let path = entry.path();
            let entry_meta =
                fs::symlink_metadata(&path).map_err(|e| io_err("inspect extracted entry", e))?;
            if metadata_is_symlink_or_reparse(&entry_meta) {
                return Err(WindowsProvisionError::UnsafeArchiveEntry {
                    part: part.name.to_string(),
                    detail: "extracted entry is a symlink or reparse point",
                });
            }
            if entry_meta.file_type().is_dir() {
                stack.push((path, depth + 1));
            } else if entry_meta.file_type().is_file() {
                files += 1;
            } else {
                return Err(WindowsProvisionError::UnsafeArchiveEntry {
                    part: part.name.to_string(),
                    detail: "extracted entry is a special non-regular file",
                });
            }
        }
    }
    if files == 0 {
        return Err(WindowsProvisionError::ExtractFailed {
            part: part.name.to_string(),
            detail: "extracted subtree contained no regular files".to_owned(),
        });
    }
    Ok(())
}

fn write_stamp_atomically(
    root: &Path,
    stamp_path: &Path,
    parts: &[WindowsRelinkPart],
) -> Result<(), WindowsProvisionError> {
    let content = render_stamp(parts);
    let tmp = root.join(format!(
        "{}.tmp-{}-{}",
        WINDOWS_PROVISION_STAMP_NAME,
        std::process::id(),
        next_seq()
    ));
    let write_res = (|| -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(io_err("write provision stamp", err));
    }
    if let Ok(meta) = fs::symlink_metadata(stamp_path) {
        if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
            let _ = fs::remove_file(&tmp);
            return Err(WindowsProvisionError::UnsafePath(
                "provision stamp target is not a regular file",
            ));
        }
        let _ = fs::remove_file(stamp_path);
    }
    if let Err(err) = fs::rename(&tmp, stamp_path) {
        let _ = fs::remove_file(&tmp);
        return Err(io_err("promote provision stamp", err));
    }
    Ok(())
}

fn redact_paths(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "no diagnostic output".to_owned();
    }
    let mut scrubbed = trimmed.to_owned();
    let mut prefixes = Vec::new();
    for key in ["HOME", "USERPROFILE"] {
        if let Some(val) = std::env::var_os(key).and_then(|v| v.into_string().ok()) {
            let p = val.trim_end_matches(['/', '\\']);
            if !p.is_empty() && p != "/" {
                prefixes.push(p.to_owned());
            }
        }
    }
    if let Some(tmp) = std::env::temp_dir().to_str() {
        let p = tmp.trim_end_matches(['/', '\\']);
        if !p.is_empty() && p != "/" {
            prefixes.push(p.to_owned());
        }
    }
    prefixes.sort_by_key(|p| std::cmp::Reverse(p.len()));
    for prefix in prefixes {
        scrubbed = scrubbed.replace(&prefix, "<path>");
    }

    let mut out = Vec::new();
    for token in scrubbed.split_whitespace().take(64) {
        let has_drive_prefix = |s: &str| -> bool {
            let s = s.trim_start_matches(['\'', '"', '`', '(', '[', '{']);
            let b = s.as_bytes();
            b.len() >= 2
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && (b.len() == 2 && b[0].is_ascii_uppercase()
                    || b.len() >= 3
                        && (b[2] == b'\\' || b[2] == b'/' || b[2].is_ascii_alphanumeric()))
        };
        let has_drive = has_drive_prefix(token)
            || token
                .split_once('=')
                .is_some_and(|(_, rhs)| has_drive_prefix(rhs));
        let has_path_char = token.contains('/') || token.contains('\\') || token.contains('~');
        if has_path_char || has_drive {
            if let Some((prefix, _)) = token.split_once('=') {
                let safe_prefix = !prefix.is_empty()
                    && prefix.len() <= 32
                    && prefix
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
                if safe_prefix {
                    out.push(format!("{prefix}=<path>"));
                    continue;
                }
            }
            out.push("<path>".to_owned());
        } else {
            out.push(token.to_owned());
        }
    }
    out.join(" ")
}
