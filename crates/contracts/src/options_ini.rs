//! Key-preserving merge for the flat `KEY=VALUE` files the pinned runtime reads
//! (`relink_options.ini` and `relink_env.txt`).
//!
//! Both files are line based with no sections. `#` lines are notes. The runtime
//! keeps the player's `pad_` and `key_` control lines in the same file, so a
//! merge must change only the keys it is asked to and keep every other line,
//! the line-ending style and a leading byte-order mark as they were.
//!
//! The two readers differ. `relink_env.txt` is read tolerantly (byte-order mark,
//! indentation and blanks around the name are ignored), so [`merge`] and
//! [`apply_file`] match keys the same way. `relink_options.ini` is read with an
//! exact string compare of everything before the first `=`, so [`merge_exact`]
//! and [`apply_file_exact`] only treat a line as the key when it matches byte
//! for byte; a decorated line is invisible to the runtime and is left alone.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// One change to a flat key file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IniEdit {
    pub key: String,
    /// `Some(value)` sets the key; `None` removes every copy of it.
    pub value: Option<String>,
}

impl IniEdit {
    /// Creates an edit that sets `key` to `value` (replacing the first copy and
    /// dropping duplicates, or appending if absent).
    pub fn set(key: &str, value: &str) -> Self {
        Self {
            key: key.to_owned(),
            value: Some(value.to_owned()),
        }
    }

    /// Creates an edit that removes every line matching `key`.
    pub fn remove(key: &str) -> Self {
        Self {
            key: key.to_owned(),
            value: None,
        }
    }
}

/// Splits a line into its body and trailing line terminator (`"\r\n"`, `"\n"`, or `""`).
fn split_terminator(line: &str) -> (&str, &str) {
    if let Some(body) = line.strip_suffix("\r\n") {
        (body, "\r\n")
    } else if let Some(body) = line.strip_suffix('\n') {
        (body, "\n")
    } else {
        (line, "")
    }
}

/// Returns the key of a `KEY=VALUE` line and the prefix (byte-order mark and
/// indentation) in front of it, or `None` for notes, blanks and other lines.
fn parse_key(body: &str, exact: bool) -> Option<(&str, &str)> {
    if exact {
        let (key, _) = body.split_once('=')?;
        return Some(("", key));
    }
    let after_bom = body.strip_prefix('\u{feff}').unwrap_or(body);
    let trimmed = after_bom.trim_start_matches([' ', '\t']);
    if trimmed.starts_with('#') {
        return None;
    }
    let (key, _) = trimmed.split_once('=')?;
    let prefix = &body[..body.len() - trimmed.len()];
    Some((prefix, key.trim_end_matches([' ', '\t'])))
}

/// Applies `edits` to `text` and returns the merged text.
///
/// A set replaces the first copy of its key in place and drops later copies;
/// a key that is absent is appended. A removal drops every copy. All other
/// lines are returned unchanged. When the text uses CRLF, appended lines do too.
pub fn merge(text: &str, edits: &[IniEdit]) -> String {
    merge_with(text, edits, false)
}

/// Like [`merge`], for a reader that compares the text before the first `=`
/// exactly (`relink_options.ini`): a line with a byte-order mark, indentation
/// or blanks around the key is not that key, so it is kept as it is and the
/// key is appended where the reader will see it.
pub fn merge_exact(text: &str, edits: &[IniEdit]) -> String {
    merge_with(text, edits, true)
}

/// Shared line-by-line merge implementation for tolerant (`exact = false`) and
/// byte-exact (`exact = true`) key matching.
fn merge_with(text: &str, edits: &[IniEdit], exact: bool) -> String {
    // Preserve CRLF style if any line in the original file uses it.
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut written = vec![false; edits.len()];
    let mut out = String::with_capacity(text.len() + 64);

    for line in text.split_inclusive('\n') {
        let (body, terminator) = split_terminator(line);
        let edit = parse_key(body, exact).and_then(|(prefix, key)| {
            edits
                .iter()
                .position(|e| e.key == key)
                .map(|index| (prefix, index))
        });
        match edit {
            None => out.push_str(line),
            Some((prefix, index)) => {
                // `position` finds the first edit for a key; later ones are ignored.
                if let (Some(value), false) = (&edits[index].value, written[index]) {
                    written[index] = true;
                    out.push_str(prefix);
                    out.push_str(&edits[index].key);
                    out.push('=');
                    out.push_str(value);
                    out.push_str(if terminator.is_empty() {
                        eol
                    } else {
                        terminator
                    });
                }
            }
        }
    }

    // Append keys that had no matching line in the input, deduplicating repeated edits.
    for (index, edit) in edits.iter().enumerate() {
        let first = edits.iter().position(|e| e.key == edit.key) == Some(index);
        let Some(value) = &edit.value else { continue };
        if written[index] || !first {
            continue;
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(eol);
        }
        out.push_str(&edit.key);
        out.push('=');
        out.push_str(value);
        out.push_str(eol);
    }
    out
}

/// Merges `edits` into the file at `path` and replaces it atomically (temporary
/// file in the same folder, flushed, then renamed). A missing file counts as
/// empty. Returns whether the file changed; an unchanged file is not rewritten.
pub fn apply_file(path: &Path, edits: &[IniEdit]) -> io::Result<bool> {
    apply_file_with(path, edits, false)
}

/// Like [`apply_file`], using [`merge_exact`] for the key match.
pub fn apply_file_exact(path: &Path, edits: &[IniEdit]) -> io::Result<bool> {
    apply_file_with(path, edits, true)
}

/// Decodes bytes one char per byte (a leading UTF-8 byte-order mark becomes
/// `U+FEFF`, which no single byte can map to), so a file in any code page can
/// go through the text merge and come back byte for byte.
fn widen(bytes: &[u8]) -> String {
    let (bom, rest) = match bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        Some(rest) => (true, rest),
        None => (false, bytes),
    };
    let mut out = String::with_capacity(bytes.len());
    if bom {
        out.push('\u{feff}');
    }
    out.extend(rest.iter().map(|&b| char::from(b)));
    out
}

/// Encodes a widened string back to raw bytes, restoring `U+FEFF` to the
/// 3-byte UTF-8 BOM and truncating every other character to its original byte.
fn narrow(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for c in text.chars() {
        if c == '\u{feff}' {
            out.extend_from_slice(&[0xef, 0xbb, 0xbf]);
        } else {
            out.push(c as u32 as u8);
        }
    }
    out
}

/// Reads `path` (if present), applies `edits`, and atomically writes the file
/// only when its bytes actually changed, retrying transient Windows NTFS
/// `MoveFileExW` / delete-pending sharing contention.
fn apply_file_with(path: &Path, edits: &[IniEdit], exact: bool) -> io::Result<bool> {
    #[cfg(windows)]
    {
        const ERROR_ACCESS_DENIED: i32 = 5;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        const MAX_ATTEMPTS: usize = 32;
        let mut attempts = 0;
        loop {
            match apply_file_once(path, edits, exact) {
                Err(err)
                    if matches!(
                        err.raw_os_error(),
                        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
                    ) && attempts < MAX_ATTEMPTS =>
                {
                    attempts += 1;
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                other => return other,
            }
        }
    }
    #[cfg(not(windows))]
    {
        apply_file_once(path, edits, exact)
    }
}

/// Performs one atomic read-merge-stage-rename pass over `path`.
fn apply_file_once(path: &Path, edits: &[IniEdit], exact: bool) -> io::Result<bool> {
    // The runtime reads these files as raw bytes, so a hand-edited file in an
    // ANSI code page is valid input and must survive unchanged.
    let (existing, inherited) = match read_existing(path)? {
        Some((bytes, permissions)) => (Some(bytes), permissions),
        None => (None, None),
    };
    let merged: Vec<u8> = match existing.as_deref().map(std::str::from_utf8) {
        None => merge_with("", edits, exact).into_bytes(),
        Some(Ok(text)) => merge_with(text, edits, exact).into_bytes(),
        Some(Err(_)) => {
            // Non-UTF-8 input goes through 1-to-1 byte widening so unedited bytes survive verbatim.
            let wide: Vec<IniEdit> = edits
                .iter()
                .map(|e| IniEdit {
                    key: widen(e.key.as_bytes()),
                    value: e.value.as_ref().map(|v| widen(v.as_bytes())),
                })
                .collect();
            let text = widen(existing.as_deref().unwrap_or_default());
            narrow(&merge_with(&text, &wide, exact))
        }
    };
    if existing.as_deref() == Some(merged.as_slice()) {
        return Ok(false);
    }

    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;

    let (temp, mut file) = create_temporary(path, name)?;
    // Write, chmod via fd, fsync, close, and rename atomically; remove staging file on any error.
    let result = (|| {
        file.write_all(&merged)?;
        // Through the open handle, never by name: a swapped-in symlink must not
        // receive the chmod.
        if let Some(permissions) = inherited {
            file.set_permissions(permissions)?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map(|()| true)
}

/// Largest existing file read for a merge. Real files are a few hundred bytes.
pub const MAX_EXISTING_BYTES: u64 = 1024 * 1024;

/// Reads the existing file, bounded. Refuses anything that is not a regular
/// file (a FIFO would block, a device never ends) and anything over
/// [`MAX_EXISTING_BYTES`]. Also returns the permissions to carry over, taken
/// only when the path itself is a regular file, never from a symlink's target,
/// with the setuid, setgid and sticky bits cleared.
fn read_existing(path: &Path) -> io::Result<Option<(Vec<u8>, Option<fs::Permissions>)>> {
    use std::io::Read;
    let refuse = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    match fs::metadata(path) {
        Ok(meta) if !meta.is_file() => {
            return Err(refuse("existing settings path is not a regular file"))
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let file = fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(refuse("existing settings path is not a regular file"));
    }
    if meta.len() > MAX_EXISTING_BYTES {
        return Err(refuse("existing settings file is too large"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_EXISTING_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_EXISTING_BYTES {
        return Err(refuse("existing settings file is too large"));
    }
    let own = match fs::symlink_metadata(path) {
        Ok(link) if link.file_type().is_file() => Some(link.permissions()),
        _ => None,
    };
    #[cfg(unix)]
    let own = own.map(|p| {
        use std::os::unix::fs::PermissionsExt;
        fs::Permissions::from_mode(p.mode() & 0o777)
    });
    Ok(Some((bytes, own)))
}

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Creates a fresh staging file beside `path`. `create_new` refuses an existing
/// name or symlink, and the per-call sequence keeps concurrent callers apart.
fn create_temporary(path: &Path, name: &std::ffi::OsStr) -> io::Result<(PathBuf, fs::File)> {
    for _ in 0..64 {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let mut temp_name = std::ffi::OsString::from(".");
        temp_name.push(name);
        temp_name.push(format!(".tmp-{}-{}", std::process::id(), sequence));
        let temp = path.with_file_name(temp_name);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&temp) {
            Ok(file) => return Ok((temp, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a unique staging file",
    ))
}

// The only unit test here plants a symlink, so the module is Unix-only;
// compiling it empty elsewhere leaves its imports unused.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Plants a symlink at the very name the next call will try first and checks
    /// that `create_new` refuses it instead of writing through it. This is the
    /// only unit test that stages a file, so the sequence it reads is the one
    /// the call uses.
    #[cfg(unix)]
    #[test]
    fn staging_refuses_a_symlink_planted_at_the_next_temp_name() {
        let dir = std::env::temp_dir().join(format!("oot-ini-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        fs::write(&victim, "keep me\n").unwrap();
        let path = dir.join("relink_options.ini");

        let next = TEMP_SEQUENCE.load(Ordering::Relaxed);
        let planted = dir.join(format!(
            ".relink_options.ini.tmp-{}-{}",
            std::process::id(),
            next
        ));
        std::os::unix::fs::symlink(&victim, &planted).unwrap();

        assert!(apply_file_exact(&path, &[IniEdit::set("resolution", "1")]).unwrap());

        assert!(
            TEMP_SEQUENCE.load(Ordering::Relaxed) > next + 1,
            "planted name was not tried"
        );
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), "resolution=1\n");
        assert!(fs::symlink_metadata(&planted)
            .unwrap()
            .file_type()
            .is_symlink());
        fs::remove_dir_all(&dir).unwrap();
    }
}
