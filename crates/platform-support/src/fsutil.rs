// SPDX-License-Identifier: MIT
//! Streaming FIPS 180-4 SHA-256, tree-permission helpers, retryable removal,
//! git work-tree detection, and bounded recursive directory copies.
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0`
//! (`b9766eba18fad132cf24f34225b66f62abd141dc`), commit
//! `0d88f99d5eaac9b09c9f043de0c289f7000a85d4` (`crates/universal-core/src/fsutil.rs`, MIT).
//! Lineage:
//! - `iannitram/ACNH-Universal` `crates/core/src/fsutil.rs` and
//!   `crates/core/src/prepare/deliver.rs` (`remove_dir_retrying`) @
//!   `b7cc8f74405e32454a227ebd36d80239091b688a` (MIT).
//! - Streaming FIPS 180-4 SHA-256 compression loop adapted from
//!   `bundle::sha256_hex` (`iannitram/Uncharted-Universal` @ `52e8ea74fdbd`, MIT).
//! - Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! - Copyright (c) 2026 ACNHRecomp contributors
//! - Copyright (c) 2026 iannitram and universal-libs contributors

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::ffi::OsStr;
use std::fmt::{self, Write as _};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

/// Streaming read/copy buffer size (`64 KiB`).
pub const BLOCK: usize = 64 * 1024;

/// Maximum directory recursion depth permitted by bounded tree-copy helpers.
pub const MAX_COPY_DEPTH: usize = 64;

/// Path-neutral error returned by [`fsutil`](self) operations (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsutilError {
    /// Short name of the operation that failed.
    pub operation: &'static str,
    /// Underlying `std::io::ErrorKind`.
    pub kind: io::ErrorKind,
    /// Path-neutral diagnostic detail.
    pub detail: String,
}

impl FsutilError {
    fn from_io(operation: &'static str, err: io::Error) -> Self {
        Self {
            operation,
            kind: err.kind(),
            detail: err.kind().to_string(),
        }
    }

    fn custom(operation: &'static str, kind: io::ErrorKind, detail: impl Into<String>) -> Self {
        Self {
            operation,
            kind,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for FsutilError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} failed ({}): {}",
            self.operation, self.kind, self.detail
        )
    }
}

impl std::error::Error for FsutilError {}

// ---------------------------------------------------------------------------
// Pure-std FIPS 180-4 SHA-256 (streaming)
// ---------------------------------------------------------------------------

const SHA256_INIT: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: SHA256_INIT,
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = data.len().min(64 - self.buf_len);
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finish_bytes(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for byte in &mut self.buf[self.buf_len..] {
                *byte = 0;
            }
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf = [0u8; 64];
            self.buf_len = 0;
        }
        for byte in &mut self.buf[self.buf_len..56] {
            *byte = 0;
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let final_block = self.buf;
        Self::compress(&mut self.state, &final_block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.into_iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn finish_hex(self) -> String {
        let digest = self.finish_bytes();
        let mut hex = String::with_capacity(64);
        for byte in digest {
            let _ = write!(hex, "{byte:02x}");
        }
        hex
    }
}

/// Computes the 32-byte FIPS 180-4 SHA-256 digest of `bytes`.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finish_bytes()
}

/// Computes the lowercase FIPS 180-4 SHA-256 hex digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finish_hex()
}

/// Streams `path` in [`BLOCK`] chunks and returns `(byte_len, lowercase_sha256_hex)`.
pub fn size_and_sha256(path: &Path) -> Result<(u64, String), FsutilError> {
    let mut file = File::open(path).map_err(|e| FsutilError::from_io("open", e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; BLOCK];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| FsutilError::from_io("read", e))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        hasher.update(&buf[..n]);
    }
    Ok((total, hasher.finish_hex()))
}

#[cfg(unix)]
fn same_underlying_file(canon_from: &Path, canon_to: &Path) -> Result<bool, FsutilError> {
    use std::os::unix::fs::MetadataExt;
    let m_from = fs::metadata(canon_from).map_err(|e| FsutilError::from_io("stat source", e))?;
    let m_to = fs::metadata(canon_to).map_err(|e| FsutilError::from_io("stat destination", e))?;
    Ok(m_from.dev() == m_to.dev() && m_from.ino() == m_to.ino())
}

#[cfg(not(unix))]
fn same_underlying_file(_canon_from: &Path, _canon_to: &Path) -> Result<bool, FsutilError> {
    Ok(false)
}

/// Copies `from` to `to` in [`BLOCK`] chunks while computing its SHA-256 digest.
///
/// Refuses copying a file onto itself when `to` already exists and
/// `canonicalize(from) == canonicalize(to)` before truncating `to`. Creates
/// missing parent directories and preserves source file permissions.
pub fn copy_and_sha256(from: &Path, to: &Path) -> Result<String, FsutilError> {
    if to.exists() {
        let canon_from =
            fs::canonicalize(from).map_err(|e| FsutilError::from_io("canonicalize source", e))?;
        let canon_to = fs::canonicalize(to)
            .map_err(|e| FsutilError::from_io("canonicalize destination", e))?;
        let same_file = canon_from == canon_to || same_underlying_file(&canon_from, &canon_to)?;
        if same_file {
            return Err(FsutilError::custom(
                "copy_and_sha256",
                io::ErrorKind::InvalidInput,
                "source and destination refer to the same file",
            ));
        }
    }

    if let Some(parent) = to.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| FsutilError::from_io("create parent dir", e))?;
    }

    let src_perms = fs::metadata(from)
        .map_err(|e| FsutilError::from_io("stat source", e))?
        .permissions();
    let mut src = File::open(from).map_err(|e| FsutilError::from_io("open source", e))?;
    let mut dst = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(to)
        .map_err(|e| FsutilError::from_io("open destination", e))?;

    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; BLOCK];
    loop {
        let n = src
            .read(&mut buf)
            .map_err(|e| FsutilError::from_io("read source", e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        dst.write_all(&buf[..n])
            .map_err(|e| FsutilError::from_io("write destination", e))?;
    }
    dst.flush()
        .map_err(|e| FsutilError::from_io("flush destination", e))?;
    drop(dst);

    fs::set_permissions(to, src_perms)
        .map_err(|e| FsutilError::from_io("set destination permissions", e))?;
    Ok(hasher.finish_hex())
}

// ---------------------------------------------------------------------------
// Tree permissions & retryable removal
// ---------------------------------------------------------------------------

fn set_readonly(path: &Path, readonly: bool, is_dir: bool) -> Result<(), FsutilError> {
    let mut perms = fs::symlink_metadata(path)
        .map_err(|e| FsutilError::from_io("stat entry", e))?
        .permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = perms.mode();
        let next = if readonly {
            mode & !0o222
        } else if is_dir {
            mode | 0o700
        } else {
            mode | 0o200
        };
        perms.set_mode(next);
    }
    #[cfg(not(unix))]
    {
        let _ = is_dir;
        perms.set_readonly(readonly);
    }
    fs::set_permissions(path, perms).map_err(|e| FsutilError::from_io("set permissions", e))
}

/// Recursively marks files and directories under `dir` read-only.
///
/// Skips symlinks and marks each directory read-only **after** traversing its
/// children so recursion is never blocked.
pub fn make_read_only_recursive(dir: &Path) -> Result<(), FsutilError> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(FsutilError::from_io("stat path", e)),
    };
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        let entries = fs::read_dir(dir).map_err(|e| FsutilError::from_io("read dir", e))?;
        for entry in entries {
            let entry = entry.map_err(|e| FsutilError::from_io("read dir entry", e))?;
            let ftype = entry
                .file_type()
                .map_err(|e| FsutilError::from_io("stat dir entry", e))?;
            if ftype.is_symlink() {
                continue;
            }
            if ftype.is_dir() {
                make_read_only_recursive(&entry.path())?;
            } else {
                set_readonly(&entry.path(), true, false)?;
            }
        }
        set_readonly(dir, true, true)?;
    } else {
        set_readonly(dir, true, false)?;
    }
    Ok(())
}

/// Recursively makes `dir` and its descendants owner-writable without granting
/// world-write permissions (`0o022`) on Unix.
///
/// Returns `Ok(())` if `dir` does not exist. Skips symlinks and makes each
/// directory writable **before** reading its children.
pub fn make_writable_recursive(dir: &Path) -> Result<(), FsutilError> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(FsutilError::from_io("stat path", e)),
    };
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        set_readonly(dir, false, true)?;
        let entries = fs::read_dir(dir).map_err(|e| FsutilError::from_io("read dir", e))?;
        for entry in entries {
            let entry = entry.map_err(|e| FsutilError::from_io("read dir entry", e))?;
            let ftype = entry
                .file_type()
                .map_err(|e| FsutilError::from_io("stat dir entry", e))?;
            if ftype.is_symlink() {
                continue;
            }
            if ftype.is_dir() {
                make_writable_recursive(&entry.path())?;
            } else {
                set_readonly(&entry.path(), false, false)?;
            }
        }
    } else {
        set_readonly(dir, false, false)?;
    }
    Ok(())
}

/// Removes `dir` after recursively restoring owner-write permissions.
///
/// Returns `Ok(())` when `dir` does not exist. Unlinks symlinks and regular
/// files directly without following symlinks.
pub fn remove_tree_writable(dir: &Path) -> Result<(), FsutilError> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(FsutilError::from_io("stat path", e)),
    };
    if meta.file_type().is_symlink() {
        fs::remove_file(dir).map_err(|e| FsutilError::from_io("remove symlink", e))
    } else if meta.is_dir() {
        make_writable_recursive(dir)?;
        fs::remove_dir_all(dir).map_err(|e| FsutilError::from_io("remove dir tree", e))
    } else {
        let _ = set_readonly(dir, false, false);
        fs::remove_file(dir).map_err(|e| FsutilError::from_io("remove file", e))
    }
}

/// Removes `dir` using up to 5 attempts separated by 1-second waits.
pub fn remove_dir_retrying(dir: &Path) -> io::Result<()> {
    remove_dir_retrying_with(
        dir,
        5,
        || thread::sleep(Duration::from_secs(1)),
        |p| fs::remove_dir_all(p),
    )
}

/// Removes `dir` using a caller-supplied retry count, wait hook, and removal function.
///
/// Treats a missing directory (`symlink_metadata` error or `NotFound`) as `Ok(())`.
pub fn remove_dir_retrying_with<F, W>(
    dir: &Path,
    tries: usize,
    mut wait: W,
    mut remove: F,
) -> io::Result<()>
where
    F: FnMut(&Path) -> io::Result<()>,
    W: FnMut(),
{
    let attempts = tries.max(1);
    if fs::symlink_metadata(dir).is_err() {
        return Ok(());
    }
    let mut last_err = None;
    for attempt in 0..attempts {
        match remove(dir) {
            Ok(()) => return Ok(()),
            Err(err)
                if err.kind() == io::ErrorKind::NotFound || fs::symlink_metadata(dir).is_err() =>
            {
                return Ok(());
            }
            Err(err) => {
                last_err = Some(err);
                if attempt + 1 < attempts {
                    wait();
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("remove_dir_retrying exhausted attempts")))
}

// ---------------------------------------------------------------------------
// Git work-tree detection
// ---------------------------------------------------------------------------

/// Returns the nearest ancestor of `path` that is an existing directory,
/// falling back to `"."`.
pub fn nearest_existing_dir(path: &Path) -> &Path {
    path.ancestors()
        .find(|p| p.is_dir())
        .unwrap_or_else(|| Path::new("."))
}

/// Returns the nearest ancestor of `path` containing a `.git` directory or file.
pub fn git_work_tree(path: &Path) -> Option<PathBuf> {
    let abs = std::path::absolute(path).ok()?;
    abs.ancestors()
        .find(|ancestor| ancestor.join(".git").symlink_metadata().is_ok())
        .map(Path::to_path_buf)
}

/// Result of querying whether a path lies inside a Git work tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitTree {
    /// Confirmed inside a Git work tree.
    Inside,
    /// Confirmed outside any Git work tree.
    Outside,
    /// Could not be determined (fail-closed, `M10`-safe message).
    Unknown(String),
}

/// Callback executing `git` with the provided argument slice, returning
/// `Some((success, stdout, stderr))` or `None` if `git` could not be started.
pub type GitRun<'a> = &'a dyn Fn(&[&str]) -> Option<(bool, String, String)>;

/// Fail-closed check for whether `existing` is inside a Git work tree using `run`.
pub fn git_in_work_tree(existing: &Path, run: GitRun<'_>) -> GitTree {
    let folder = nearest_existing_dir(existing);
    let Some(folder_str) = folder.to_str() else {
        return GitTree::Unknown("non-utf8 working path".to_owned());
    };
    match run(&["-C", folder_str, "rev-parse", "--is-inside-work-tree"]) {
        Some((true, ans, _)) if ans.trim() == "true" => GitTree::Inside,
        Some((true, _, _)) => GitTree::Outside,
        Some((false, _, err)) if err.to_ascii_lowercase().contains("not a git repository") => {
            GitTree::Outside
        }
        Some((false, _, _)) => {
            GitTree::Unknown("git rev-parse exited with non-zero status".to_owned())
        }
        None => GitTree::Unknown("git binary unavailable".to_owned()),
    }
}

/// Executes host `git` with `stdin(Stdio::null())` and delegates to [`git_in_work_tree`].
pub fn host_git_in_work_tree(existing: &Path) -> GitTree {
    let runner = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .ok()?;
        Some((
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    };
    git_in_work_tree(existing, &runner)
}

// ---------------------------------------------------------------------------
// Bounded recursive tree copies
// ---------------------------------------------------------------------------

/// Recursively copies files and directories from `from` to `to`, ignoring
/// symlinks, special files, `.DS_Store`, and entries matching `skip`.
///
/// Enforces [`MAX_COPY_DEPTH`].
pub fn copy_tree_skipping<F>(from: &Path, to: &Path, skip: &F) -> Result<(), FsutilError>
where
    F: Fn(&OsStr) -> bool,
{
    copy_tree_skipping_inner(from, to, skip, 0)
}

fn copy_tree_skipping_inner<F>(
    from: &Path,
    to: &Path,
    skip: &F,
    depth: usize,
) -> Result<(), FsutilError>
where
    F: Fn(&OsStr) -> bool,
{
    if depth > MAX_COPY_DEPTH {
        return Err(FsutilError::custom(
            "copy_tree_skipping",
            io::ErrorKind::InvalidData,
            "directory nesting exceeded maximum copy depth",
        ));
    }
    fs::create_dir_all(to).map_err(|e| FsutilError::from_io("create destination dir", e))?;
    let entries = fs::read_dir(from).map_err(|e| FsutilError::from_io("read source dir", e))?;
    for entry in entries {
        let entry = entry.map_err(|e| FsutilError::from_io("read dir entry", e))?;
        let name = entry.file_name();
        if name == OsStr::new(".DS_Store") || skip(&name) {
            continue;
        }
        let ftype = entry
            .file_type()
            .map_err(|e| FsutilError::from_io("stat dir entry", e))?;
        if ftype.is_symlink() {
            continue;
        }
        let src_path = entry.path();
        let dst_path = to.join(&name);
        if ftype.is_dir() {
            copy_tree_skipping_inner(&src_path, &dst_path, skip, depth + 1)?;
        } else if ftype.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|e| FsutilError::from_io("copy file", e))?;
        }
    }
    Ok(())
}

/// Recursively copies files and directories from `src` to `dst`, following
/// symlinks via `fs::metadata` while skipping `.DS_Store` and special files.
///
/// Enforces [`MAX_COPY_DEPTH`] so symlink cycles fail cleanly with an error
/// instead of overflowing the stack.
pub fn copy_tree_following_links(src: &Path, dst: &Path) -> Result<(), FsutilError> {
    copy_tree_following_inner(src, dst, 0)
}

fn copy_tree_following_inner(src: &Path, dst: &Path, depth: usize) -> Result<(), FsutilError> {
    if depth > MAX_COPY_DEPTH {
        return Err(FsutilError::custom(
            "copy_tree_following_links",
            io::ErrorKind::InvalidData,
            "directory nesting or symlink cycle exceeded maximum copy depth",
        ));
    }
    fs::create_dir_all(dst).map_err(|e| FsutilError::from_io("create destination dir", e))?;
    let entries = fs::read_dir(src).map_err(|e| FsutilError::from_io("read source dir", e))?;
    for entry in entries {
        let entry = entry.map_err(|e| FsutilError::from_io("read dir entry", e))?;
        let name = entry.file_name();
        if name == OsStr::new(".DS_Store") {
            continue;
        }
        let src_path = entry.path();
        let meta = match fs::metadata(&src_path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(FsutilError::from_io("stat source entry", e)),
        };
        let dst_path = dst.join(&name);
        if meta.is_dir() {
            copy_tree_following_inner(&src_path, &dst_path, depth + 1)?;
        } else if meta.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|e| FsutilError::from_io("copy file", e))?;
        }
    }
    Ok(())
}
