// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Adapted from `iannitram/universal-libs` `crates/universal-core/src/stage.rs`
//! @ `c777a1ca3b257136e95ff0bc5b7c5e2eaf918b2b`
//! (written for `iannitram/universal-libs`, a build-pipeline lesson from a Windows port, 2026-12).
//!
//! Stage stamps: is a build stage, or one unit of it, already done for exactly these inputs?
//!
//! Each unit (a module, a library, a shader set) gets a stamp file holding its **full recipe**
//! (every flag, variant, profile, target, and tool version that changes the output) and the
//! hash of its inputs. [`stage_done`] is "every [`up_to_date`]", and [`stale_units`] names the
//! ones to rebuild. A flipped flag in one unit's recipe makes the stage not done and rebuilds
//! only that unit.
//!
//! A stamp that is damaged, truncated, from another format version, a symlink, or unreadable
//! counts as stale, never as done. Stamps are written whole or not at all (a temp file, synced,
//! then renamed over the old one).
//!
//! Diagnostics redact host directory paths (`M10`), reporting only the unit name and the
//! error kind or reason.
//!
//! ```no_run
//! use std::path::Path;
//! use oot_platform_support::stage_stamp::{stage_done, stale_units, write_stamp};
//!
//! let dir = Path::new("stamps");
//! let units = [("main", "opt=2\n", "0123abcd")];
//! if !stage_done(dir, &units) {
//!     for unit in stale_units(dir, &units) {
//!         let _ = unit;
//!     }
//!     write_stamp(dir, "main", "opt=2\n", "0123abcd").unwrap();
//! }
//! ```

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic per-process counter preventing `.tmp` filename collisions on coarse clock ticks.
static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);

/// The first line of every stamp. A different first line (an older format) reads as stale.
const MAGIC: &str = "universal-core stage stamp v1";

/// The longest unit name, in bytes.
const MAX_UNIT_LEN: usize = 128;

/// Windows device names: `con.stamp` opens the console, not a file.
const WINDOWS_DEVICE_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Errors returned by stage-stamp operations.
///
/// [`fmt::Display`] intentionally omits raw host filesystem paths (`M10`), reporting only the
/// unit name and the error kind or reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageStampError {
    /// The unit name violates cross-OS filename or reserved-device rules.
    InvalidUnitName(String),
    /// The input hash contains `\n` or `\r`, which would corrupt the single-line header.
    InvalidInputHash {
        /// The unit whose input hash was rejected.
        unit: String,
    },
    /// The destination directory or stamp file is a symbolic link.
    SymlinkRejected {
        /// The unit associated with the rejected symbolic link.
        unit: String,
    },
    /// A filesystem operation failed while preparing, writing, or clearing a stamp.
    Io {
        /// The unit being processed when the I/O error occurred.
        unit: String,
        /// The high-level operation (`"create-dir"`, `"write"`, or `"clear"`).
        operation: &'static str,
        /// The OS-independent I/O error kind.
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

/// Convenience result alias for stage-stamp operations.
pub type Result<T> = std::result::Result<T, StageStampError>;

/// Whether `unit` can name a stamp file on every OS: 1 to 128 of ASCII letters, digits, `-`,
/// `_` and `.`; not starting or ending with `.`; not a Windows device name (`con`, `nul.x`,
/// `COM1`). No path separators, so a stamp never lands outside its folder.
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

/// The stamp file for `unit` in `dir`: `<dir>/<unit>.stamp`. Errors on an invalid unit name.
pub fn stamp_path(dir: &Path, unit: &str) -> Result<PathBuf> {
    if !valid_unit_name(unit) {
        return Err(StageStampError::InvalidUnitName(unit.to_owned()));
    }
    Ok(dir.join(format!("{unit}.stamp")))
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// The exact bytes of a stamp. The recipe's length is recorded, so a truncated stamp never
/// matches. `None` when the input hash has a line break (it is one line in the stamp).
fn render(recipe: &str, input_hash: &str) -> Option<String> {
    if input_hash.contains(['\n', '\r']) {
        return None;
    }
    Some(format!(
        "{MAGIC}\ninput-hash {input_hash}\nrecipe-bytes {}\n{recipe}",
        recipe.len()
    ))
}

/// Records that `unit` was built from `recipe` and inputs hashing to `input_hash`. Call it only
/// after the unit's outputs are complete. Creates `dir` if needed and replaces an older stamp
/// whole: the new stamp is written to a temp file, synced, and renamed into place; on an error
/// the temp file is removed and the old stamp is left as it was.
///
/// Errors on an invalid unit name, an input hash with a line break, a symlink directory or
/// stamp target, or a file error.
pub fn write_stamp(dir: &Path, unit: &str, recipe: &str, input_hash: &str) -> Result<()> {
    let path = stamp_path(dir, unit)?;
    let text = render(recipe, input_hash).ok_or_else(|| StageStampError::InvalidInputHash {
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

/// Removes `unit`'s stamp so the unit reads as stale; call it before rebuilding, so a build that
/// fails halfway never looks done. A missing stamp is fine. Rejects symlink destinations or
/// symlink stamp files.
pub fn clear_stamp(dir: &Path, unit: &str) -> Result<()> {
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

/// Whether `unit`'s stamp records exactly this recipe and input hash. False when the stamp is
/// missing, damaged, unreadable, a symbolic link, or from another format, when any byte of the
/// recipe differs, and for an invalid unit name.
pub fn up_to_date(dir: &Path, unit: &str, recipe: &str, input_hash: &str) -> bool {
    let (Ok(path), Some(want)) = (stamp_path(dir, unit), render(recipe, input_hash)) else {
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

/// Whether the whole stage is done: every `(unit, recipe, input_hash)` is [`up_to_date`]. The
/// stage check and the per-unit check are the same helper, so a flag a unit's recipe carries
/// can never be skipped by the stage. An empty list is done (there is nothing to build).
pub fn stage_done(dir: &Path, units: &[(&str, &str, &str)]) -> bool {
    units
        .iter()
        .all(|(unit, recipe, hash)| up_to_date(dir, unit, recipe, hash))
}

/// The units that need building, in the order given: every `(unit, recipe, input_hash)` that is
/// not [`up_to_date`]. Empty exactly when [`stage_done`] is true.
pub fn stale_units(dir: &Path, units: &[(&str, &str, &str)]) -> Vec<String> {
    units
        .iter()
        .filter(|(unit, recipe, hash)| !up_to_date(dir, unit, recipe, hash))
        .map(|(unit, _, _)| (*unit).to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let p = std::env::temp_dir()
                .join(format!("oot-stage-{tag}-{}-{nanos}", std::process::id()));
            TempDir(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const HASH: &str = "0123abcd";
    const MAIN: &str = "variant=default\nopt=2\n";
    const MAIN_FLIPPED: &str = "variant=speedfix\nopt=2\n";
    const AUDIO: &str = "variant=default\nopt=2\nsimd=on\n";

    fn units(main_recipe: &str) -> [(&str, &str, &str); 2] {
        [("main", main_recipe, HASH), ("audio", AUDIO, HASH)]
    }

    #[test]
    fn a_fresh_stage_is_not_done() {
        let t = TempDir::new("fresh");
        assert!(!stage_done(&t.0, &units(MAIN)));
        assert_eq!(stale_units(&t.0, &units(MAIN)), ["main", "audio"]);
    }

    #[test]
    fn the_stage_is_done_once_every_stamp_is_written() {
        let t = TempDir::new("done");
        for (unit, recipe, hash) in units(MAIN) {
            write_stamp(&t.0, unit, recipe, hash).unwrap();
        }
        assert!(stage_done(&t.0, &units(MAIN)));
        assert!(stale_units(&t.0, &units(MAIN)).is_empty());
        // Writing again replaces the stamp whole and leaves no temp files behind.
        write_stamp(&t.0, "main", MAIN, HASH).unwrap();
        let mut names: Vec<String> = fs::read_dir(&t.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["audio.stamp", "main.stamp"]);
    }

    #[test]
    fn a_flag_flip_rebuilds_only_that_unit() {
        let t = TempDir::new("flip");
        for (unit, recipe, hash) in units(MAIN) {
            write_stamp(&t.0, unit, recipe, hash).unwrap();
        }
        let flipped = units(MAIN_FLIPPED);
        assert!(!stage_done(&t.0, &flipped));
        assert_eq!(stale_units(&t.0, &flipped), ["main"]);
        clear_stamp(&t.0, "main").unwrap();
        assert!(!up_to_date(&t.0, "main", MAIN, HASH));
        write_stamp(&t.0, "main", MAIN_FLIPPED, HASH).unwrap();
        assert!(stage_done(&t.0, &flipped));
        assert_eq!(stale_units(&t.0, &units(MAIN)), ["main"]);
    }

    #[test]
    fn a_changed_input_hash_is_stale() {
        let t = TempDir::new("hash");
        write_stamp(&t.0, "main", MAIN, HASH).unwrap();
        assert!(up_to_date(&t.0, "main", MAIN, HASH));
        assert!(!up_to_date(&t.0, "main", MAIN, "0123abce"));
    }

    #[test]
    fn a_damaged_stamp_is_stale() {
        let t = TempDir::new("damaged");
        write_stamp(&t.0, "main", MAIN, HASH).unwrap();
        let path = stamp_path(&t.0, "main").unwrap();
        let good = fs::read(&path).unwrap();

        fs::write(&path, &good[..good.len() - 3]).unwrap();
        assert!(!up_to_date(&t.0, "main", MAIN, HASH));
        let mut longer = good.clone();
        longer.extend_from_slice(b"opt=3\n");
        fs::write(&path, &longer).unwrap();
        assert!(!up_to_date(&t.0, "main", MAIN, HASH));
        fs::write(&path, [0xff, 0x00, 0x13]).unwrap();
        assert!(!up_to_date(&t.0, "main", MAIN, HASH));
        fs::write(&path, b"").unwrap();
        assert!(!up_to_date(&t.0, "main", MAIN, HASH));
        let other = String::from_utf8(good.clone())
            .unwrap()
            .replace(MAGIC, "universal-core stage stamp v0");
        fs::write(&path, other).unwrap();
        assert!(!up_to_date(&t.0, "main", MAIN, HASH));
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(!up_to_date(&t.0, "main", MAIN, HASH));
        fs::remove_dir(&path).unwrap();

        fs::write(&path, &good).unwrap();
        assert!(up_to_date(&t.0, "main", MAIN, HASH));
    }

    #[test]
    fn unit_names_are_checked() {
        let t = TempDir::new("names");
        for bad in [
            "",
            ".",
            "..",
            ".hidden",
            "a/b",
            "a\\b",
            "../escape",
            "c:x",
            "x y",
            "nul",
            "CON",
            "com1.main",
            "lpt9",
            "trailing.",
            "\u{e9}",
            &"a".repeat(129),
        ] {
            assert!(!valid_unit_name(bad), "{bad:?}");
            assert!(write_stamp(&t.0, bad, MAIN, HASH).is_err(), "{bad:?}");
            assert!(!up_to_date(&t.0, bad, MAIN, HASH), "{bad:?}");
            assert!(clear_stamp(&t.0, bad).is_err(), "{bad:?}");
        }
        for good in [
            "main",
            "libfoo-1.2_x64",
            "a",
            "console",
            "nullable",
            "com10",
        ] {
            assert!(valid_unit_name(good), "{good:?}");
        }
        assert!(valid_unit_name(&"a".repeat(128)));
        assert!(!t.0.exists());
    }

    #[test]
    fn an_input_hash_with_a_line_break_is_refused() {
        let t = TempDir::new("hashnl");
        assert!(write_stamp(&t.0, "main", MAIN, "ab\ncd").is_err());
        assert!(!up_to_date(&t.0, "main", MAIN, "ab\ncd"));
    }

    #[test]
    fn clearing_a_missing_stamp_is_fine() {
        let t = TempDir::new("clear");
        clear_stamp(&t.0, "main").unwrap();
    }

    #[test]
    fn an_empty_stage_is_done() {
        let t = TempDir::new("empty");
        assert!(stage_done(&t.0, &[]));
        assert!(stale_units(&t.0, &[]).is_empty());
    }

    #[test]
    fn error_display_redacts_host_paths() {
        let err = StageStampError::Io {
            unit: "main".to_owned(),
            operation: "write",
            kind: io::ErrorKind::PermissionDenied,
        };
        let msg = err.to_string();
        assert!(msg.contains("main"));
        assert!(msg.contains("write"));
        assert!(msg.contains("PermissionDenied"));
        assert!(!msg.contains('/'));
        assert!(!msg.contains('\\'));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_dir_and_stamp_are_rejected() {
        use std::os::unix::fs::symlink;

        let t = TempDir::new("symlink");
        let real = t.0.join("real");
        let link = t.0.join("link");
        fs::create_dir_all(&real).unwrap();
        symlink(&real, &link).unwrap();

        assert!(matches!(
            write_stamp(&link, "main", MAIN, HASH),
            Err(StageStampError::SymlinkRejected { .. })
        ));
        assert!(matches!(
            clear_stamp(&link, "main"),
            Err(StageStampError::SymlinkRejected { .. })
        ));
        assert!(!up_to_date(&link, "main", MAIN, HASH));

        let real_stamp = real.join("target.stamp");
        fs::write(&real_stamp, b"x").unwrap();
        let sym_stamp = real.join("main.stamp");
        symlink(&real_stamp, &sym_stamp).unwrap();
        assert!(matches!(
            write_stamp(&real, "main", MAIN, HASH),
            Err(StageStampError::SymlinkRejected { .. })
        ));
        assert!(matches!(
            clear_stamp(&real, "main"),
            Err(StageStampError::SymlinkRejected { .. })
        ));
        assert!(!up_to_date(&real, "main", MAIN, HASH));
    }

    #[test]
    fn repeated_write_stamp_never_collides() {
        let t = TempDir::new("loop");
        for i in 0..32 {
            let hash = format!("hash-{i}");
            write_stamp(&t.0, "main", MAIN, &hash).unwrap();
            assert!(up_to_date(&t.0, "main", MAIN, &hash));
        }
        let mut names: Vec<String> = fs::read_dir(&t.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["main.stamp"]);
    }
}
