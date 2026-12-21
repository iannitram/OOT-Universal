// SPDX-License-Identifier: MIT
//! Pure-`std` command-line option scanner and `--json` error formatter.
//!
//! Adapted from `iannitram/universal-libs` `crates/universal-core/src/cli.rs`
//! (commits `11d8efa97a1449607c47964aca74d8081c3d6178` and
//! `3b0157b645b7f4046533e916170eb774022886df`, MIT; lineage
//! `iannitram/ACNH-Universal` `crates/cli/src/{options,lib}.rs` @
//! `b7cc8f74405e32454a227ebd36d80239091b688a`, Copyright (c) BelmanteGu
//! (SuperMarioWonderRecomp), ACNHRecomp contributors, and iannitram and
//! universal-libs contributors).
//!
//! Zero external dependencies (`std`-only) and no platform `#[cfg]` gates.
//!
//! # Contract
//!
//! ```text
//! <app> <command> [action] [positionals...] [--flag value | --flag=value]... [--json] [--version] [--help|-h] [-- positionals...]
//! ```
//!
//! - `--help` / `-h` and `--version` exit [`EXIT_OK`] (`0`).
//! - Runtime errors exit [`EXIT_FAILED`] (`1`), emitting plain text on `err`
//!   or `{"code":"<escaped>"}` on `out` when `--json` is set ([`fail`]).
//! - Unknown commands or usage errors ([`ScanError`]) exit [`EXIT_USAGE`] (`2`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt::{self, Write as _};
use std::io::Write;

/// Exit code for `--help`, `-h`, or `--version`.
pub const EXIT_OK: i32 = 0;

/// Exit code for a runtime error; with `--json`, its code is written to `out`.
pub const EXIT_FAILED: i32 = 1;

/// Exit code for an unknown command or CLI usage error.
pub const EXIT_USAGE: i32 = 2;

/// Trait implemented by option structs passed to [`fail`].
pub trait Common {
    /// Returns `true` when `--json` output mode was requested.
    fn json(&self) -> bool;
}

/// Implements [`Common`] for option structs that expose a `json: bool` field.
///
/// Hygienic across external crates:
/// `oot_platform_support::oot_cli_common!(MyOptions, OtherOptions);`.
#[macro_export]
macro_rules! oot_cli_common {
    ($($type:ty),* $(,)?) => {
        $(impl $crate::cli_scanner::Common for $type {
            fn json(&self) -> bool {
                self.json
            }
        })*
    };
}

/// Error exposing a stable machine-readable code for `--json` output.
pub trait Coded: fmt::Display {
    /// Stable error code serialized into `{"code":"..."}`.
    fn code(&self) -> &str;
}

/// Specification of what a single command accepts.
#[derive(Debug, Clone, Copy, Default)]
pub struct Accepts<'a> {
    /// Flags (long like `"--out"` or short like `"-o"`) that require a value.
    pub values: &'a [&'a str],
    /// Flags that take no value.
    pub bools: &'a [&'a str],
    /// When `true`, the first positional argument is captured in [`Raw::action`].
    pub action: bool,
    /// Maximum number of positional arguments after `action` (if any).
    pub extra: usize,
    /// Every flag known to any command so flags belonging to another command
    /// report [`ScanError::NotTaken`] instead of [`ScanError::Unknown`].
    pub known: &'a [&'a str],
}

/// Parsed flags and positionals before mapping into a command-specific struct.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Raw {
    /// Whether `--json` was supplied.
    pub json: bool,
    /// Whether `--help` or `-h` was supplied.
    pub help: bool,
    /// Whether `--version` was supplied.
    pub version: bool,
    /// First positional when [`Accepts::action`] is `true`.
    pub action: Option<String>,
    /// Remaining positional arguments (including everything after `--` and bare `-`).
    pub positionals: Vec<String>,
    /// Value flags in appearance order; [`Raw::value`] returns the last one.
    pub values: Vec<(String, String)>,
    /// Boolean flags in appearance order.
    pub bools: Vec<String>,
}

impl Raw {
    /// Returns the last value supplied for `flag`.
    pub fn value(&self, flag: &str) -> Option<String> {
        self.values
            .iter()
            .rev()
            .find(|(name, _)| name == flag)
            .map(|(_, value)| value.clone())
    }

    /// Returns `true` when boolean `flag` was supplied.
    pub fn has(&self, flag: &str) -> bool {
        self.bools.iter().any(|name| name == flag)
    }
}

impl Common for Raw {
    fn json(&self) -> bool {
        self.json
    }
}

/// Why [`scan`] rejected a command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanError {
    /// Unrecognized flag or unexpected extra positional argument.
    Unknown(String),
    /// Flag exists on another command, or a value was attached (`--flag=val`)
    /// to a flag that takes no value.
    NotTaken {
        /// Name of the command being scanned.
        command: String,
        /// Rejected flag name (without `=value`).
        flag: String,
    },
    /// Value flag appeared without a following argument.
    NeedsValue(String),
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScanError::Unknown(arg) => write!(f, "unknown option {arg}"),
            ScanError::NotTaken { command, flag } => write!(f, "{command} does not take {flag}"),
            ScanError::NeedsValue(flag) => write!(f, "{flag} needs a value"),
        }
    }
}

impl std::error::Error for ScanError {}

impl Coded for ScanError {
    fn code(&self) -> &str {
        match self {
            ScanError::Unknown(_) => "unknown_option",
            ScanError::NotTaken { .. } => "option_not_taken",
            ScanError::NeedsValue(_) => "missing_value",
        }
    }
}

fn push_positional(raw: &mut Raw, accepts: &Accepts<'_>, arg: String) -> Result<(), ScanError> {
    if accepts.action && raw.action.is_none() {
        raw.action = Some(arg);
        return Ok(());
    }
    if raw.positionals.len() < accepts.extra {
        raw.positionals.push(arg);
        return Ok(());
    }
    Err(ScanError::Unknown(arg))
}

fn is_builtin_bool(flag: &str) -> bool {
    matches!(flag, "--json" | "--help" | "-h" | "--version")
}

fn record_builtin_bool(raw: &mut Raw, flag: &str) {
    match flag {
        "--json" => raw.json = true,
        "--help" | "-h" => raw.help = true,
        "--version" => raw.version = true,
        _ => {}
    }
}

/// Scans `args` (the words following the command name) against `accepts`.
///
/// Supports `--long`, `--long=value` (including empty `--long=`), `-s`,
/// clustered short flags (`-abc`), attached short values (`-oVal` / `-o=Val`),
/// separate short values (`-o val`), `--` end-of-options sentinel, and bare
/// `-` as a positional argument.
pub fn scan(command: &str, args: &[String], accepts: &Accepts<'_>) -> Result<Raw, ScanError> {
    let mut raw = Raw::default();
    let mut index = 0;
    let mut end_of_options = false;

    while index < args.len() {
        let arg = &args[index];

        if end_of_options || arg == "-" || !arg.starts_with('-') {
            push_positional(&mut raw, accepts, arg.clone())?;
            index += 1;
            continue;
        }

        if arg == "--" {
            end_of_options = true;
            index += 1;
            continue;
        }

        if arg.starts_with("--") {
            let (flag, inline) = match arg.split_once('=') {
                Some((flag, value)) => (flag, Some(value.to_owned())),
                None => (arg.as_str(), None),
            };
            if is_builtin_bool(flag) {
                if inline.is_some() {
                    return Err(ScanError::NotTaken {
                        command: command.to_owned(),
                        flag: flag.to_owned(),
                    });
                }
                record_builtin_bool(&mut raw, flag);
                index += 1;
                continue;
            }
            if accepts.bools.contains(&flag) {
                if inline.is_some() {
                    return Err(ScanError::NotTaken {
                        command: command.to_owned(),
                        flag: flag.to_owned(),
                    });
                }
                raw.bools.push(flag.to_owned());
                index += 1;
                continue;
            }
            if accepts.values.contains(&flag) {
                let value = match inline {
                    Some(value) => {
                        index += 1;
                        value
                    }
                    None => {
                        let value = args
                            .get(index + 1)
                            .ok_or_else(|| ScanError::NeedsValue(flag.to_owned()))?
                            .clone();
                        index += 2;
                        value
                    }
                };
                raw.values.push((flag.to_owned(), value));
                continue;
            }
            if accepts.known.contains(&flag) {
                return Err(ScanError::NotTaken {
                    command: command.to_owned(),
                    flag: flag.to_owned(),
                });
            }
            return Err(ScanError::Unknown(arg.clone()));
        }

        // Short flags: `-s`, clustered `-abc`, attached `-oVal` / `-o=Val`, or separate `-o val`.
        for (offset, ch) in arg[1..].char_indices() {
            let short = format!("-{ch}");
            let remaining = &arg[1 + offset + ch.len_utf8()..];
            if is_builtin_bool(&short) {
                if remaining.starts_with('=') {
                    return Err(ScanError::NotTaken {
                        command: command.to_owned(),
                        flag: short,
                    });
                }
                record_builtin_bool(&mut raw, &short);
                continue;
            }
            if accepts.bools.contains(&short.as_str()) {
                if remaining.starts_with('=') {
                    return Err(ScanError::NotTaken {
                        command: command.to_owned(),
                        flag: short,
                    });
                }
                raw.bools.push(short);
                continue;
            }
            if accepts.values.contains(&short.as_str()) {
                if !remaining.is_empty() {
                    let val = remaining.strip_prefix('=').unwrap_or(remaining);
                    raw.values.push((short, val.to_owned()));
                } else {
                    let val = args
                        .get(index + 1)
                        .ok_or_else(|| ScanError::NeedsValue(short.clone()))?
                        .clone();
                    raw.values.push((short, val));
                    index += 1;
                }
                break;
            }
            if accepts.known.contains(&short.as_str()) {
                return Err(ScanError::NotTaken {
                    command: command.to_owned(),
                    flag: short,
                });
            }
            return Err(ScanError::Unknown(short));
        }
        index += 1;
    }

    Ok(raw)
}

/// Escapes `text` as the inner content of a JSON string (without outer quotes).
///
/// Escapes `"`, `\`, `\b`, `\f`, `\n`, `\r`, `\t`, and all remaining ASCII
/// control characters `0x00..=0x1f` as lowercase `\u00xx`. Valid multi-byte
/// UTF-8 sequences are preserved verbatim.
pub fn escape_json_str(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) <= 0x1f => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// Formats a single-line `--json` error object `{"code":"<escaped>"}`.
pub fn json_error_line(code: &str) -> String {
    format!("{{\"code\":\"{}\"}}", escape_json_str(code))
}

/// Writes `error` in the format requested by `options` and returns `exit`.
///
/// With `--json`, writes [`json_error_line`] to `out`; otherwise writes the
/// plain `Display` message to `err`.
pub fn fail<O, E>(
    options: &O,
    out: &mut dyn Write,
    err: &mut dyn Write,
    error: &E,
    exit: i32,
) -> i32
where
    O: Common + ?Sized,
    E: Coded + ?Sized,
{
    let _ = if options.json() {
        writeln!(out, "{}", json_error_line(error.code()))
    } else {
        writeln!(err, "{error}")
    };
    exit
}

#[cfg(test)]
mod tests {
    use super::*;

    const KNOWN: &[&str] = &[
        "--alpha", "--beta", "--colour", "--loud", "--quiet", "-a", "-o",
    ];
    const PAINT: Accepts<'static> = Accepts {
        values: &["--alpha", "--beta", "-o"],
        bools: &["--loud", "-a"],
        action: false,
        extra: 2,
        known: KNOWN,
    };

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn parses_long_short_clustered_and_sentinel() {
        let raw = scan(
            "paint",
            &args(&["-aoVal", "--alpha=", "--beta", "x=y", "--", "--loud", "-"]),
            &PAINT,
        )
        .expect("valid args");
        assert!(raw.has("-a"));
        assert_eq!(raw.value("-o").as_deref(), Some("Val"));
        assert_eq!(raw.value("--alpha").as_deref(), Some(""));
        assert_eq!(raw.value("--beta").as_deref(), Some("x=y"));
        assert_eq!(raw.positionals, vec!["--loud", "-"]);
    }

    #[test]
    fn json_escaping_handles_controls_and_utf8() {
        let escaped = escape_json_str("a\"b\\c\n\r\t\u{08}\u{0c}\u{00}\u{1f}é");
        assert_eq!(escaped, "a\\\"b\\\\c\\n\\r\\t\\b\\f\\u0000\\u001f\u{00e9}");
        assert_eq!(
            json_error_line("bad\n\"code\""),
            "{\"code\":\"bad\\n\\\"code\\\"\"}"
        );
    }

    struct LocalOpts {
        json: bool,
    }
    crate::oot_cli_common!(LocalOpts);

    #[test]
    fn fail_honors_json_flag() {
        let opts = LocalOpts { json: true };
        let err = ScanError::NeedsValue("--alpha".into());
        let mut out = Vec::new();
        let mut stderr = Vec::new();
        let code = fail(&opts, &mut out, &mut stderr, &err, EXIT_USAGE);
        assert_eq!(code, EXIT_USAGE);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "{\"code\":\"missing_value\"}\n"
        );
        assert!(stderr.is_empty());
    }
}
