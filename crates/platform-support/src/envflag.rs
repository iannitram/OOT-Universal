// SPDX-License-Identifier: MIT
// Adapted from iannitram/universal-libs crates/universal-core/src/envflag.rs
// @ b9766eba18fad132cf24f34225b66f62abd141dc (commit f899d94a4cd506c0b541d3baaf6a188a48c08031)
// Ported from iannitram/ACNH-Universal crates/envflag/src/lib.rs
// @ b7cc8f74405e32454a227ebd36d80239091b688a (commit e998551b)
// Copyright (c) 2026 iannitram and universal-libs contributors
//! Boolean environment switches: one rule for every on/off switch a port reads.
//!
//! ```
//! use oot_platform_support::envflag;
//! assert!(envflag::parse("1"));
//! assert!(!envflag::parse("off"));
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::ffi::{OsStr, OsString};

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// Parses a UTF-8 environment switch value.
///
/// Empty strings, `"0"`, `"false"`, `"off"`, and `"no"` (ASCII case-insensitive after trimming
/// ASCII whitespace) evaluate to `false`; all other values evaluate to `true`.
#[must_use]
pub fn parse(value: &str) -> bool {
    let v = value.trim_matches(is_space);
    !(v.is_empty()
        || v == "0"
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("no"))
}

/// Parses an [`OsStr`] environment switch value (non-UTF-8 values evaluate to `true`).
#[must_use]
pub fn parse_os(value: &OsStr) -> bool {
    value.to_str().is_none_or(parse)
}

/// Resolves an optional [`OsStr`] switch value, returning `unset` when `None`.
#[must_use]
pub fn resolve(value: Option<&OsStr>, unset: bool) -> bool {
    value.map_or(unset, parse_os)
}

/// Reads and parses a named switch via a caller-supplied lookup function.
pub fn get_with(lookup: impl Fn(&str) -> Option<OsString>, name: &str) -> Option<bool> {
    lookup(name).map(|v| parse_os(&v))
}

/// Resolves a named switch via a caller-supplied lookup function with default `unset`.
pub fn flag_with(lookup: impl Fn(&str) -> Option<OsString>, name: &str, unset: bool) -> bool {
    resolve(lookup(name).as_deref(), unset)
}

/// Reads and parses a named switch from the current process environment.
#[must_use]
pub fn get(name: &str) -> Option<bool> {
    get_with(|n| std::env::var_os(n), name)
}

/// Reads a named switch from the process environment, defaulting to `false` when unset.
#[must_use]
pub fn flag(name: &str) -> bool {
    flag_or(name, false)
}

/// Reads a named switch from the process environment, defaulting to `unset` when unset.
#[must_use]
pub fn flag_or(name: &str, unset: bool) -> bool {
    flag_with(|n| std::env::var_os(n), name, unset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const OFF: &[&str] = &[
        "",
        " ",
        "0",
        "false",
        "FALSE",
        "False",
        "off",
        "OFF",
        "Off",
        "no",
        "NO",
        "No",
        " 0 ",
        "off\n",
        "\t0\t",
        "\x0b0\x0b",
        "\x0cno\r\n",
    ];
    const ON: &[&str] = &[
        "1",
        "true",
        "TRUE",
        "on",
        "On",
        "yes",
        "YES",
        "2",
        "00",
        "01",
        "10",
        "-1",
        "anything",
        "0x0",
        "nope",
        "offline",
        "learn",
        "\u{a0}0",
        "0\u{3000}",
    ];

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn off_words_are_off() {
        for v in OFF {
            assert!(!parse(v), "{v:?} should be off");
            assert!(!parse_os(OsStr::new(v)), "{v:?} should be off");
        }
    }

    #[test]
    fn everything_else_is_on() {
        for v in ON {
            assert!(parse(v), "{v:?} should be on");
            assert!(parse_os(OsStr::new(v)), "{v:?} should be on");
        }
    }

    #[test]
    fn unset_takes_the_default() {
        assert!(resolve(None, true));
        assert!(!resolve(None, false));
        let lookup = env(&[]);
        assert_eq!(get_with(&lookup, "SYNTHETIC_SWITCH"), None);
        assert!(flag_with(&lookup, "SYNTHETIC_SWITCH", true));
        assert!(!flag_with(&lookup, "SYNTHETIC_SWITCH", false));
    }

    #[test]
    fn set_values_override_the_default() {
        for unset in [false, true] {
            assert!(!resolve(Some(OsStr::new("0")), unset));
            assert!(resolve(Some(OsStr::new("1")), unset));
            assert!(!resolve(Some(OsStr::new("")), unset));
        }
        let lookup = env(&[("A", "0"), ("B", "yes"), ("C", ""), ("D", "Off")]);
        assert_eq!(get_with(&lookup, "A"), Some(false));
        assert_eq!(get_with(&lookup, "B"), Some(true));
        assert_eq!(get_with(&lookup, "C"), Some(false));
        assert!(!flag_with(&lookup, "A", true));
        assert!(flag_with(&lookup, "B", false));
        assert!(!flag_with(&lookup, "C", true));
        assert!(!flag_with(&lookup, "D", true));
    }

    #[test]
    fn process_environment_readers_agree_on_an_unset_name() {
        let name = "UNIVERSAL_CORE_ENVFLAG_NEVER_SET_7F3A";
        assert_eq!(get(name), None);
        assert!(!flag(name));
        assert!(flag_or(name, true));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_is_on() {
        use std::os::unix::ffi::OsStrExt;
        assert!(parse_os(OsStr::from_bytes(&[0xff, 0x30])));
        assert!(resolve(Some(OsStr::from_bytes(&[0xff])), false));
    }

    #[cfg(windows)]
    #[test]
    fn non_unicode_is_on() {
        use std::os::windows::ffi::OsStringExt;
        let value = OsString::from_wide(&[0xD800, 0x30]);
        assert!(parse_os(&value));
        assert!(resolve(Some(&value), false));
    }
}
