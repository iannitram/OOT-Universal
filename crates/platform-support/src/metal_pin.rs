// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
// Copyright (c) 2026 seedds
// Copyright (c) 2026 jhaizhou
// Copyright (c) 2026 LNPANDY and NX2Apple contributors
// Adapted from LNPANDY/NX2Apple frontend/Sources/NXCore/MetalPin.swift at commit
// 90f2e6e22654aee88d3df09bcbcab86af4633dfd. See licenses/nx2apple-MIT.txt.
//! Metal compiler toolchain version-floor and pinned-lock verification (`#416`).
//!
//! Pure-Rust port of `MetalPin`: parses `Apple metal version <maj>.<min> (metalfe-<maj>.<min>[.<patch>])`
//! banners, parses tab-separated `dmsh_chain.lock` pins, enforces the same-generation
//! [`MINIMUM_METAL_VERSION`] floor, and reports host-path-free mismatches (`M10`).

use std::collections::BTreeMap;
use std::fmt;

/// Canonical relative lock file path inside the Apple shader chain tree.
pub const METAL_LOCK_PATH: &str = "dm/gfx/tools/dmsh_chain.lock";

/// Lock key for the macOS Metal compiler (`metal_macosx`).
pub const LOCK_KEY_MACOSX: &str = "metal_macosx";

/// Lock key for the iOS Metal compiler (`metal_iphoneos`).
pub const LOCK_KEY_IPHONEOS: &str = "metal_iphoneos";

/// Minimum accepted Metal compiler version (`32023.920.0`, Xcode 27.0 floor).
pub const MINIMUM_METAL_VERSION: MetalVersion = MetalVersion::new(32023, 920, 0);

/// Parsed Apple Metal compiler version tuple `(major, minor, patch)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MetalVersion {
    /// Leading Metal generation number (e.g. `32023`).
    pub major: u32,
    /// Minor Metal toolchain version (e.g. `920`).
    pub minor: u32,
    /// Patch number from `metalfe-*` (defaults to `0` when omitted).
    pub patch: u32,
}

impl MetalVersion {
    /// Constructs a [`MetalVersion`] from `(major, minor, patch)`.
    #[must_use]
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }
}

impl fmt::Display for MetalVersion {
    /// Formats the version tuple as `major.minor.patch`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// One compiler pin mismatch reported by [`find_metal_mismatches`].
///
/// Contains only logical tool keys and version banners—never host paths (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetalPinMismatch {
    /// Lock key (`metal_macosx` or `metal_iphoneos`).
    pub key: String,
    /// Expected pinned banner from `dmsh_chain.lock`.
    pub pinned: String,
    /// Observed compiler banner reported on the machine.
    pub found: String,
}

impl fmt::Display for MetalPinMismatch {
    /// Formats a host-path-free mismatch diagnostic (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Metal compiler mismatch for `{}`: pinned `{}`, found `{}`",
            self.key, self.pinned, self.found
        )
    }
}

/// Parses an ASCII unsigned decimal prefix from `s`, returning `(value, rest)`.
fn parse_digits(s: &str) -> Option<(u32, &str)> {
    let end = s
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(s.len());
    if end == 0 {
        return None;
    }
    let val = s.get(..end)?.parse::<u32>().ok()?;
    Some((val, s.get(end..)?))
}

/// Parses an Apple Metal `--version` banner into a [`MetalVersion`].
///
/// Matches `^Apple metal version (\d+)\.(\d+) \(metalfe-\d+\.\d+(?:\.(\d+))?\)$`
/// after trimming surrounding ASCII whitespace. A missing patch number defaults to `0`.
#[must_use]
pub fn parse_metal_version(banner: &str) -> Option<MetalVersion> {
    let s = banner.trim();
    let rest = s.strip_prefix("Apple metal version ")?;
    let (major, rest) = parse_digits(rest)?;
    let rest = rest.strip_prefix('.')?;
    let (minor, rest) = parse_digits(rest)?;
    let rest = rest.strip_prefix(" (metalfe-")?;
    let (_fe_major, rest) = parse_digits(rest)?;
    let rest = rest.strip_prefix('.')?;
    let (_fe_minor, rest) = parse_digits(rest)?;
    let patch = if let Some(after_dot) = rest.strip_prefix('.') {
        let (p, after_p) = parse_digits(after_dot)?;
        if after_p != ")" {
            return None;
        }
        p
    } else if rest == ")" {
        0
    } else {
        return None;
    };
    Some(MetalVersion::new(major, minor, patch))
}

/// Parses tab-separated `key\tvalue` entries from `dmsh_chain.lock`, ignoring blank lines
/// and `#` comments.
#[must_use]
pub fn parse_metal_lock(text: &str) -> BTreeMap<String, String> {
    let mut pins = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('\t') {
            let key = key.trim();
            let value = value.trim();
            if !key.is_empty() && !value.is_empty() {
                pins.insert(key.to_owned(), value.to_owned());
            }
        }
    }
    pins
}

/// Returns `true` when `found` can satisfy the `tested` pin under the `MetalPin` floor rule.
///
/// Requires the same leading major generation (`found.major == tested.major`). When `tested`
/// shares [`MINIMUM_METAL_VERSION`]'s generation and [`MINIMUM_METAL_VERSION`] is older than
/// `tested`, the effective floor lowers to [`MINIMUM_METAL_VERSION`]; otherwise the floor is
/// `tested`.
#[must_use]
pub fn metal_builds_on(tested: MetalVersion, found: MetalVersion) -> bool {
    if found.major != tested.major {
        return false;
    }
    let floor = if tested.major == MINIMUM_METAL_VERSION.major && MINIMUM_METAL_VERSION < tested {
        MINIMUM_METAL_VERSION
    } else {
        tested
    };
    found >= floor
}

/// Compares parsed `lock` pins against observed compiler banners (`now`).
///
/// Always checks `metal_macosx`; checks `metal_iphoneos` only when `include_ios` is `true`.
/// Missing entries in `now` are not reported as mismatches (caller reports missing tools
/// separately).
#[must_use]
pub fn find_metal_mismatches(
    lock: &BTreeMap<String, String>,
    now: &BTreeMap<String, String>,
    include_ios: bool,
) -> Vec<MetalPinMismatch> {
    let keys: &[&str] = if include_ios {
        &[LOCK_KEY_MACOSX, LOCK_KEY_IPHONEOS]
    } else {
        &[LOCK_KEY_MACOSX]
    };
    let mut mismatches = Vec::new();
    for &key in keys {
        let Some(pinned) = lock.get(key) else {
            continue;
        };
        let Some(found) = now.get(key) else {
            continue;
        };
        let compatible = match (parse_metal_version(pinned), parse_metal_version(found)) {
            (Some(tested), Some(actual)) => metal_builds_on(tested, actual),
            _ => found.trim() == pinned.trim(),
        };
        if !compatible {
            mismatches.push(MetalPinMismatch {
                key: key.to_owned(),
                pinned: pinned.clone(),
                found: found.clone(),
            });
        }
    }
    mismatches
}

#[cfg(test)]
mod tests {
    use super::*;

    const PINNED_BANNER: &str = "Apple metal version 32023.922 (metalfe-32023.922.4)";

    #[test]
    fn parses_valid_banners_with_and_without_patch_and_rejects_malformed() {
        assert_eq!(
            parse_metal_version("Apple metal version 32023.920 (metalfe-32023.920.0)"),
            Some(MetalVersion::new(32023, 920, 0))
        );
        assert_eq!(
            parse_metal_version("Apple metal version 32023.920 (metalfe-32023.920)"),
            Some(MetalVersion::new(32023, 920, 0))
        );
        assert_eq!(
            parse_metal_version("  Apple metal version 32023.922 (metalfe-32023.922.4)\n"),
            Some(MetalVersion::new(32023, 922, 4))
        );
        assert_eq!(
            parse_metal_version("Apple metal version 32023.920 (metalfe-32023.920.0) extra"),
            None
        );
        assert_eq!(parse_metal_version("clang version 17.0.0"), None);
        assert_eq!(parse_metal_version(""), None);
    }

    #[test]
    fn enforces_same_generation_and_xcode_27_floor() {
        let tested = parse_metal_version(PINNED_BANNER).unwrap();
        let min_with_patch =
            parse_metal_version("Apple metal version 32023.920 (metalfe-32023.920.0)").unwrap();
        let min_without_patch =
            parse_metal_version("Apple metal version 32023.920 (metalfe-32023.920)").unwrap();
        let too_old =
            parse_metal_version("Apple metal version 32023.919 (metalfe-32023.919.9)").unwrap();
        let foreign_gen =
            parse_metal_version("Apple metal version 31001.143 (metalfe-31001.143.0)").unwrap();
        let newer =
            parse_metal_version("Apple metal version 32023.930 (metalfe-32023.930.1)").unwrap();

        assert!(metal_builds_on(tested, min_with_patch));
        assert!(metal_builds_on(tested, min_without_patch));
        assert!(metal_builds_on(tested, tested));
        assert!(metal_builds_on(tested, newer));
        assert!(!metal_builds_on(tested, too_old));
        assert!(!metal_builds_on(tested, foreign_gen));
    }

    #[test]
    fn checks_macos_by_default_and_ios_only_when_requested_skipping_missing() {
        let lock_text = "\
# pinned toolchains
metal_macosx\tApple metal version 32023.922 (metalfe-32023.922.4)
metal_iphoneos\tApple metal version 32023.922 (metalfe-32023.922.4)
";
        let lock = parse_metal_lock(lock_text);
        let mut now = BTreeMap::new();
        now.insert(
            LOCK_KEY_MACOSX.to_owned(),
            "Apple metal version 32023.920 (metalfe-32023.920.0)".to_owned(),
        );
        now.insert(
            LOCK_KEY_IPHONEOS.to_owned(),
            "Apple metal version 32023.919 (metalfe-32023.919.9)".to_owned(),
        );

        assert!(find_metal_mismatches(&lock, &now, false).is_empty());

        let ios_mismatches = find_metal_mismatches(&lock, &now, true);
        assert_eq!(ios_mismatches.len(), 1);
        assert_eq!(ios_mismatches[0].key, LOCK_KEY_IPHONEOS);
        assert!(ios_mismatches[0].to_string().contains("metal_iphoneos"));

        // Missing compiler is not reported as a mismatch.
        let empty = BTreeMap::new();
        assert!(find_metal_mismatches(&lock, &empty, true).is_empty());
    }
}
