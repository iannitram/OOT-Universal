//! Key-preserving merge for the flat `KEY=VALUE` files the pinned runtime reads
//! (`relink_options.ini` and `relink_env.txt`).
//!
//! Both files are line based with no sections. `#` lines are notes. The runtime
//! keeps the player's `pad_` and `key_` control lines in the same file, so a
//! merge must change only the keys it is asked to and keep every other line,
//! the line-ending style and a leading byte-order mark as they were.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

/// One change to a flat key file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IniEdit {
    pub key: String,
    /// `Some(value)` sets the key; `None` removes every copy of it.
    pub value: Option<String>,
}

impl IniEdit {
    pub fn set(key: &str, value: &str) -> Self {
        Self {
            key: key.to_owned(),
            value: Some(value.to_owned()),
        }
    }

    pub fn remove(key: &str) -> Self {
        Self {
            key: key.to_owned(),
            value: None,
        }
    }
}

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
fn parse_key(body: &str) -> Option<(&str, &str)> {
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
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut written = vec![false; edits.len()];
    let mut out = String::with_capacity(text.len() + 64);

    for line in text.split_inclusive('\n') {
        let (body, terminator) = split_terminator(line);
        let edit = parse_key(body).and_then(|(prefix, key)| {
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
    let existing = match fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let merged = merge(existing.as_deref().unwrap_or(""), edits);
    if existing.as_deref() == Some(merged.as_str()) {
        return Ok(false);
    }

    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(name);
    temp_name.push(format!(".tmp-{}", std::process::id()));
    let temp = path.with_file_name(temp_name);

    let result = (|| {
        let mut file = fs::File::create(&temp)?;
        file.write_all(merged.as_bytes())?;
        file.sync_all()?;
        if let Ok(meta) = fs::metadata(path) {
            fs::set_permissions(&temp, meta.permissions())?;
        }
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map(|()| true)
}
