// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Adapted from `iannitram/universal-libs` `crates/universal-core/src/build_version.rs`
//! @ `322aaaaaa3e55e726f6033470867fb987748197a`
//! (lineage `iannitram/ACNH-Universal` @ `b7cc8f74405e32454a227ebd36d80239091b688a`:
//! `tools/build_version.sh`, `crates/core/src/prepare/deliver.rs` L202-214
//! (`short_build_version`), `app/build_id.rs` (`pick`), and Apple plist version checks).
//!
//! Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! Copyright (c) 2026 ACNHRecomp contributors
//!
//! The build version scheme every Universal app is stamped with, for the stores and for
//! sideloading: the display name (Android `versionName`), the rising integer (Android
//! `versionCode`, Apple/macOS `CFBundleVersion`), the dotted short version (Apple/macOS
//! `CFBundleShortVersionString`), the `<base>-<code>` label packages are named with, and the
//! commit id About shows.
//!
//! Every function here is pure: it never runs git, reads a file, or reads the environment. The
//! build script or packaging tool asks git (or reads `Cargo.toml` and the packaged
//! `BUILD_VERSION` file) and passes the answers in.

use std::fmt;

/// The base version used when neither the packaged `BUILD_VERSION` file nor `Cargo.toml` gives one.
pub const FALLBACK_BASE: &str = "0.0.0";

/// The largest `versionCode` Google Play accepts.
pub const ANDROID_VERSION_CODE_MAX: u32 = 2_100_000_000;

/// How many characters of a commit [`commit_id`] keeps.
pub const COMMIT_ID_LEN: usize = 12;

/// True for `x.y` or `x.y.z`, digits only (`^[0-9]+(\.[0-9]+){1,2}$`).
pub fn is_plain_version(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    (2..=3).contains(&parts.len()) && parts.iter().all(|p| is_digits(p))
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// The `version = "..."` of the `[workspace.package]` table in a `Cargo.toml`'s text: the table
/// starts at the line `[workspace.package]` and ends at the next line that starts with `[`; the
/// first line in it that starts with `version`, optional blanks and `=` decides. Anything but a
/// plain `x.y` or `x.y.z` (a pre-release suffix, `version.workspace = true`) gives `None`, and
/// the caller uses [`FALLBACK_BASE`]. A trailing `\r` (a CRLF file) is ignored.
pub fn workspace_version(cargo_toml: &str) -> Option<String> {
    let mut in_table = false;
    for line in cargo_toml.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with('[') {
            in_table = line == "[workspace.package]";
            continue;
        }
        let Some(rest) = line.strip_prefix("version") else {
            continue;
        };
        if !in_table || !rest.trim_start_matches([' ', '\t']).starts_with('=') {
            continue;
        }
        let value = match line.split_once('"') {
            Some((_, after)) => after.split('"').next().unwrap_or(after),
            None => line,
        };
        return is_plain_version(value).then(|| value.to_owned());
    }
    None
}

/// What a packaged source's `BUILD_VERSION` file says (the release writes it beside the source,
/// which has no `.git`). Each field is `None` when its line is missing or refused.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildVersionFile {
    /// The first `BASE_VER=` line, with any `-` or `+` suffix cut off; only a plain version.
    pub base: Option<String>,
    /// The first `COMMITS=` line, digits only.
    pub commits: Option<u64>,
}

/// Reads a `BUILD_VERSION` file's text; see [`BuildVersionFile`].
pub fn parse_build_version_file(text: &str) -> BuildVersionFile {
    let first = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key))
            .map(|value| value.strip_suffix('\r').unwrap_or(value))
    };
    let base = first("BASE_VER=")
        .map(|v| v.split(['-', '+']).next().unwrap_or(v))
        .filter(|v| is_plain_version(v))
        .map(str::to_owned);
    let commits = first("COMMITS=")
        .filter(|v| is_digits(v))
        .and_then(|v| v.parse().ok());
    BuildVersionFile { base, commits }
}

/// A release version set from outside (the release job's override variable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseOverride {
    /// The version with one leading `v` stripped; it replaces the base.
    pub base: String,
    /// Only a plain `x.y` or `x.y.z` is an exact release, named without a commit.
    pub exact: bool,
}

/// An override counts when it starts with `x.y` (optionally `v` first); anything else (empty,
/// `latest`, `v1`) is ignored and gives `None`.
pub fn release_override(value: &str) -> Option<ReleaseOverride> {
    let base = value.strip_prefix('v').unwrap_or(value);
    let mut parts = base.splitn(3, '.');
    let major = parts.next().unwrap_or("");
    let minor_lead = parts.next().unwrap_or("");
    let minor_starts = minor_lead
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_digit());
    (is_digits(major) && minor_starts).then(|| ReleaseOverride {
        base: base.to_owned(),
        exact: is_plain_version(base),
    })
}

/// The display version (Android `versionName`, the long form): the bare `base` for an exact
/// release, otherwise `<base up to its first +>+<sha>`, with `-dirty` when the tree has
/// uncommitted changes. An empty `sha` reads `unknown`.
pub fn version_name(base: &str, exact_release: bool, sha: &str, dirty: bool) -> String {
    if exact_release {
        return base.to_owned();
    }
    let base = base.split('+').next().unwrap_or(base);
    let sha = if sha.is_empty() { "unknown" } else { sha };
    let dirty = if dirty { "-dirty" } else { "" };
    format!("{base}+{sha}{dirty}")
}

/// Why [`version_code`] made no code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionCodeError {
    /// The base's numeric core is not `x`, `x.y` or `x.y.z` in digits.
    NotNumeric(String),
    /// A minor or patch of 100 or more would land in the next version's range.
    PartTooLarge(String),
    /// The code would be above [`ANDROID_VERSION_CODE_MAX`].
    OverAndroidLimit(u64),
}

impl fmt::Display for VersionCodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotNumeric(base) => write!(f, "version {base:?} is not dotted numbers"),
            Self::PartTooLarge(base) => {
                write!(f, "version {base:?} has a minor or patch of 100 or more")
            }
            Self::OverAndroidLimit(code) => {
                write!(
                    f,
                    "version code {code} is above Android's limit {ANDROID_VERSION_CODE_MAX}"
                )
            }
        }
    }
}

impl std::error::Error for VersionCodeError {}

/// The rising integer: Android `versionCode` and Apple/macOS `CFBundleVersion`.
///
/// From the numeric core of `base` (cut at the first `-`, then the first `+`; missing parts are
/// 0; leading zeros read as decimal) the base code is `major*10000 + minor*100 + patch`. When it
/// is above 0 the code is `base_code*1000 + commit_count`, otherwise `10000 + commit_count`.
///
/// Limits: a minor or patch of 100 or more is refused, because `0.1.100` and `0.2.0` would share
/// a base code. A code above [`ANDROID_VERSION_CODE_MAX`] is refused. A commit count of 1000 or
/// more runs into the next patch's range: the code still rises with every commit, but it no longer
/// names one version.
pub fn version_code(base: &str, commit_count: u64) -> Result<u32, VersionCodeError> {
    let core = base.split('-').next().unwrap_or(base);
    let core = core.split('+').next().unwrap_or(core);
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() > 3 || !parts.iter().all(|p| is_digits(p)) {
        return Err(VersionCodeError::NotNumeric(base.to_owned()));
    }
    let mut nums = [0u64; 3];
    for (slot, part) in nums.iter_mut().zip(&parts) {
        *slot = part
            .parse()
            .map_err(|_| VersionCodeError::NotNumeric(base.to_owned()))?;
    }
    let [major, minor, patch] = nums;
    if minor >= 100 || patch >= 100 {
        return Err(VersionCodeError::PartTooLarge(base.to_owned()));
    }
    let too_big = || VersionCodeError::OverAndroidLimit(u64::MAX);
    let base_code = major
        .checked_mul(10_000)
        .and_then(|m| m.checked_add(minor * 100 + patch))
        .ok_or_else(too_big)?;
    let code = if base_code > 0 {
        base_code
            .checked_mul(1000)
            .and_then(|c| c.checked_add(commit_count))
    } else {
        10_000u64.checked_add(commit_count)
    }
    .ok_or_else(too_big)?;
    if code > u64::from(ANDROID_VERSION_CODE_MAX) {
        return Err(VersionCodeError::OverAndroidLimit(code));
    }
    Ok(u32::try_from(code).expect("checked against the Android limit"))
}

/// Apple/macOS `CFBundleShortVersionString`: dotted numbers only, at most three.
///
/// Refuses empty, anything but digits and dots, a leading or trailing dot, and `..`; the
/// three-part cap matches Apple's documented form.
pub fn valid_short_version(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() <= 3 && parts.iter().all(|p| is_digits(p))
}

/// Apple/macOS `CFBundleVersion` as the packages stamp it: one integer, digits only.
pub fn valid_bundle_version(text: &str) -> bool {
    is_digits(text)
}

/// The `CFBundleShortVersionString` for `base`: cut at the first `-` or `+`, then checked with
/// [`valid_short_version`].
pub fn apple_short_version(base: &str) -> Option<String> {
    let short = base.split(['-', '+']).next().unwrap_or(base);
    valid_short_version(short).then(|| short.to_owned())
}

/// The label packages are named with, `<base>-<code>` (for example `0.11.0-1100891`), which the
/// package scripts take because it has no `+`. `base` has any `+build` suffix cut off; `None`
/// when either part is empty, the code is not digits, or the label has anything but letters,
/// digits, `.` and `-`. Not a plist value: see [`apple_short_version`].
pub fn package_version_label(base: &str, code: &str) -> Option<String> {
    let base = base.split('+').next().unwrap_or(base).trim();
    let code = code.trim();
    let label = format!("{base}-{code}");
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '.' || c == '-';
    (!base.is_empty() && is_digits(code) && label.chars().all(plain)).then_some(label)
}

/// The commit id About shows: the release's source commit when it is set, else the checkout's
/// `HEAD`, else `dev`; lowercase letters and digits, at most [`COMMIT_ID_LEN`] of them. An input
/// left empty by that filter counts as unset.
///
/// This is distinct from a bundle-mismatch identifier: never pass one as the other.
pub fn commit_id(source_commit: Option<&str>, head: Option<&str>) -> String {
    [source_commit, head]
        .into_iter()
        .flatten()
        .map(|commit| {
            commit
                .trim()
                .to_ascii_lowercase()
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(COMMIT_ID_LEN)
                .collect::<String>()
        })
        .find(|id| !id.is_empty())
        .unwrap_or_else(|| "dev".to_owned())
}

/// What the build knows, read by the caller. In a git checkout `build_version_file` is `None`;
/// in a packaged source `tags_at_head` is empty, `dirty` is false, and `commit_count` is `None`.
#[derive(Debug, Clone, Default)]
pub struct Inputs<'a> {
    /// The text of the workspace `Cargo.toml`.
    pub cargo_toml: Option<&'a str>,
    /// The text of a packaged source's `BUILD_VERSION` file.
    pub build_version_file: Option<&'a str>,
    /// The release job's version override, if it set one.
    pub release_override: Option<&'a str>,
    /// The tags on `HEAD` (`git tag --points-at HEAD`).
    pub tags_at_head: &'a [&'a str],
    /// The short commit (`git rev-parse --short HEAD`, or the packaged source's commit).
    pub sha: &'a str,
    /// Uncommitted changes in the checkout.
    pub dirty: bool,
    /// `git rev-list --count HEAD`.
    pub commit_count: Option<u64>,
}

/// The values one build is stamped with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildVersion {
    /// The base version (`BASE_VER`).
    pub base: String,
    /// See [`version_name`] (`VNAME`).
    pub name: String,
    /// See [`version_code`] (`VCODE`).
    pub code: u32,
}

/// Resolves the full build version scheme: the base is the `BUILD_VERSION` file's, else the
/// workspace version, else [`FALLBACK_BASE`]; a release override replaces it; otherwise a clean
/// `HEAD` tagged `v<base>` is an exact release. The commit count is git's, else the file's,
/// else 0.
pub fn resolve(inputs: &Inputs<'_>) -> Result<BuildVersion, VersionCodeError> {
    let file = inputs
        .build_version_file
        .map(parse_build_version_file)
        .unwrap_or_default();
    let mut base = file
        .base
        .or_else(|| inputs.cargo_toml.and_then(workspace_version))
        .unwrap_or_else(|| FALLBACK_BASE.to_owned());
    let exact = match inputs.release_override.and_then(release_override) {
        Some(release) => {
            base = release.base;
            release.exact
        }
        None => {
            base != FALLBACK_BASE
                && !inputs.dirty
                && inputs.tags_at_head.iter().any(|t| *t == format!("v{base}"))
        }
    };
    let commits = inputs.commit_count.or(file.commits).unwrap_or(0);
    Ok(BuildVersion {
        name: version_name(&base, exact, inputs.sha, inputs.dirty),
        code: version_code(&base, commits)?,
        base,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_version_reads_only_the_workspace_package_table() {
        let toml = "[package]\nversion = \"9.9.9\"\n\n[workspace.package]\nedition = \"2021\"\nversion = \"0.11.0\"\n\n[dependencies]\nversion = \"1.0\"\n";
        assert_eq!(workspace_version(toml).as_deref(), Some("0.11.0"));
        assert_eq!(workspace_version("[package]\nversion = \"1.2.3\"\n"), None);
        assert_eq!(
            workspace_version("[workspace.package]\nversion.workspace = true\n"),
            None
        );
        assert_eq!(
            workspace_version("[workspace.package]\nversion\t= \"1.2\"\r\n"),
            Some("1.2".to_owned())
        );
        // The table ends at the next header.
        assert_eq!(
            workspace_version("[workspace.package]\n[x]\nversion = \"1.2.3\"\n"),
            None
        );
        // The first version line decides, valid or not.
        assert_eq!(
            workspace_version(
                "[workspace.package]\nversion = \"1.2.3-pre\"\nversion = \"1.2.3\"\n"
            ),
            None
        );
        assert_eq!(
            workspace_version("[workspace.package]\nversion = \"1\"\n"),
            None
        );
        assert_eq!(
            workspace_version("[workspace.package]\nversion = \"1.2.3.4\"\n"),
            None
        );
        assert_eq!(workspace_version(""), None);
    }

    #[test]
    fn the_build_version_file_cuts_suffixes_and_checks_numbers() {
        let file =
            parse_build_version_file("BASE_VER=0.11.0-rc1\nVNAME=x\nCOMMITS=891\nCOMMITS=5\n");
        assert_eq!(file.base.as_deref(), Some("0.11.0"));
        assert_eq!(file.commits, Some(891));
        let file = parse_build_version_file("BASE_VER=1.2+abc\r\nCOMMITS=12x\r\n");
        assert_eq!(file.base.as_deref(), Some("1.2"));
        assert_eq!(file.commits, None);
        assert_eq!(parse_build_version_file("BASE_VER=v1.2\n").base, None);
        assert_eq!(parse_build_version_file(""), BuildVersionFile::default());
    }

    #[test]
    fn a_release_override_strips_v_and_is_exact_only_when_plain() {
        let exact = |base: &str, exact| {
            Some(ReleaseOverride {
                base: base.to_owned(),
                exact,
            })
        };
        assert_eq!(release_override("v0.12.0"), exact("0.12.0", true));
        assert_eq!(release_override("0.12"), exact("0.12", true));
        assert_eq!(release_override("0.12.0-beta"), exact("0.12.0-beta", false));
        assert_eq!(release_override("1.2.3.4"), exact("1.2.3.4", false));
        assert_eq!(release_override(""), None);
        assert_eq!(release_override("v1"), None);
        assert_eq!(release_override("latest"), None);
        assert_eq!(release_override("vv1.2"), None);
    }

    #[test]
    fn the_name_is_bare_for_a_release_and_carries_the_commit_otherwise() {
        assert_eq!(version_name("0.11.0", true, "abc1234", false), "0.11.0");
        assert_eq!(
            version_name("0.11.0", false, "abc1234", false),
            "0.11.0+abc1234"
        );
        assert_eq!(
            version_name("0.11.0", false, "abc1234", true),
            "0.11.0+abc1234-dirty"
        );
        assert_eq!(
            version_name("0.12.0-beta+x", false, "", false),
            "0.12.0-beta+unknown"
        );
    }

    #[test]
    fn the_code_is_the_base_code_times_1000_plus_the_commits() {
        assert_eq!(version_code("0.11.0", 891), Ok(1_100_891));
        assert_eq!(version_code("1.2.3", 4), Ok(10_203_004));
        assert_eq!(version_code("01.02.03", 4), Ok(10_203_004));
        assert_eq!(version_code("0.12", 7), Ok(1_200_007));
        assert_eq!(version_code("0.12.0-beta+abc", 7), Ok(1_200_007));
        assert_eq!(version_code("0.0.0", 42), Ok(10_042));
        assert_eq!(version_code("0", 0), Ok(10_000));
        // A dirty build has the same code as its commit.
        assert_eq!(version_code("0.11.0", 891), version_code("0.11.0", 891));
    }

    #[test]
    fn the_code_refuses_what_would_collide_or_break_android() {
        assert!(matches!(
            version_code("0.1.100", 0),
            Err(VersionCodeError::PartTooLarge(_))
        ));
        assert!(matches!(
            version_code("0.100.0", 0),
            Err(VersionCodeError::PartTooLarge(_))
        ));
        assert!(matches!(
            version_code("1.2.3.4", 0),
            Err(VersionCodeError::NotNumeric(_))
        ));
        assert!(matches!(
            version_code("1.2rc", 0),
            Err(VersionCodeError::NotNumeric(_))
        ));
        assert!(matches!(
            version_code("", 0),
            Err(VersionCodeError::NotNumeric(_))
        ));
        // 210.0.0 gives exactly the limit; one more commit is over it.
        assert_eq!(version_code("210.0.0", 0), Ok(ANDROID_VERSION_CODE_MAX));
        assert_eq!(
            version_code("210.0.0", 1),
            Err(VersionCodeError::OverAndroidLimit(2_100_000_001))
        );
        assert_eq!(version_code("209.99.99", 999), Ok(2_099_999_999));
        assert!(version_code("0.0.0", u64::MAX).is_err());
        assert!(version_code("99999999999999999999.0", 0).is_err());
    }

    #[test]
    fn apple_versions_are_dotted_numbers_and_one_integer() {
        assert!(valid_short_version("0.11.0"));
        assert!(valid_short_version("1"));
        for bad in [
            "",
            "0.11.0+abc",
            "0.11.0-1",
            ".1",
            "1.",
            "1..2",
            "1.2.3.4",
            "${V}",
            "0.11 0",
        ] {
            assert!(!valid_short_version(bad), "{bad}");
        }
        assert!(valid_bundle_version("1100891"));
        for bad in ["", "1.2", "12a", " 1"] {
            assert!(!valid_bundle_version(bad), "{bad}");
        }
        assert_eq!(
            apple_short_version("0.12.0-beta").as_deref(),
            Some("0.12.0")
        );
        assert_eq!(apple_short_version("0.11.0+abc").as_deref(), Some("0.11.0"));
        assert_eq!(apple_short_version("1.2.3.4"), None);
        assert_eq!(apple_short_version(""), None);
    }

    #[test]
    fn the_label_is_the_base_and_the_code_without_a_plus() {
        assert_eq!(
            package_version_label("0.11.0", "1100891").as_deref(),
            Some("0.11.0-1100891")
        );
        assert_eq!(
            package_version_label("0.11.0+abc1234", "1100891").as_deref(),
            Some("0.11.0-1100891")
        );
        assert_eq!(
            package_version_label("0.0.0", "10042\n").as_deref(),
            Some("0.0.0-10042")
        );
        // What the package scripts would refuse is never made.
        assert_eq!(package_version_label("", "1100891"), None);
        assert_eq!(package_version_label("0.11.0", ""), None);
        assert_eq!(package_version_label("0.11.0", "11x"), None);
        assert_eq!(package_version_label("0.11 0", "1100"), None);
        assert_eq!(package_version_label("../0", "1100"), None);
    }

    #[test]
    fn the_commit_id_prefers_the_source_commit_then_head_then_dev() {
        assert_eq!(
            commit_id(Some("ABCDEF0123456789"), Some("ffff")),
            "abcdef012345"
        );
        assert_eq!(commit_id(None, Some(" 0123abc\n")), "0123abc");
        assert_eq!(commit_id(Some(""), Some("beef")), "beef");
        assert_eq!(commit_id(Some("-/."), Some("beef")), "beef");
        assert_eq!(commit_id(Some("--"), Some("  ")), "dev");
        assert_eq!(commit_id(None, None), "dev");
        assert_eq!(commit_id(Some("a-b_c"), None), "abc");
        assert_eq!(COMMIT_ID_LEN, 12);
    }

    const TOML: &str = "[workspace.package]\nversion = \"0.11.0\"\n";

    #[test]
    fn resolve_follows_the_script_order() {
        let checkout = Inputs {
            cargo_toml: Some(TOML),
            sha: "abc1234",
            commit_count: Some(891),
            ..Inputs::default()
        };
        let v = resolve(&checkout).unwrap();
        assert_eq!(
            (v.base.as_str(), v.name.as_str(), v.code),
            ("0.11.0", "0.11.0+abc1234", 1_100_891)
        );

        // A clean HEAD tagged v<base> is a release; a dirty one is not.
        let tags = ["v0.11.0"];
        let tagged = Inputs {
            tags_at_head: &tags,
            ..checkout.clone()
        };
        assert_eq!(resolve(&tagged).unwrap().name, "0.11.0");
        let dirty = Inputs {
            dirty: true,
            ..tagged.clone()
        };
        assert_eq!(resolve(&dirty).unwrap().name, "0.11.0+abc1234-dirty");

        // An override replaces the base; a pre-release one keeps the commit.
        let over = Inputs {
            release_override: Some("v0.12.0"),
            ..checkout.clone()
        };
        assert_eq!(
            resolve(&over).unwrap(),
            BuildVersion {
                base: "0.12.0".into(),
                name: "0.12.0".into(),
                code: 1_200_891,
            }
        );
        let beta = Inputs {
            release_override: Some("0.12.0-beta"),
            ..checkout.clone()
        };
        assert_eq!(resolve(&beta).unwrap().name, "0.12.0-beta+abc1234");

        // A packaged source reads its BUILD_VERSION file.
        let packaged = Inputs {
            cargo_toml: Some(TOML),
            build_version_file: Some("BASE_VER=0.10.2\nCOMMITS=700\n"),
            sha: "",
            ..Inputs::default()
        };
        let v = resolve(&packaged).unwrap();
        assert_eq!((v.name.as_str(), v.code), ("0.10.2+unknown", 1_002_700));

        // Nothing readable: 0.0.0 and 10000 + commits; never a release, even when tagged v0.0.0.
        let tags = ["v0.0.0"];
        let bare = Inputs {
            tags_at_head: &tags,
            commit_count: Some(3),
            ..Inputs::default()
        };
        let v = resolve(&bare).unwrap();
        assert_eq!(
            (v.base.as_str(), v.name.as_str(), v.code),
            ("0.0.0", "0.0.0+unknown", 10_003)
        );
        let pre = Inputs {
            cargo_toml: Some("[workspace.package]\nversion = \"1.0.0-pre\"\n"),
            ..Inputs::default()
        };
        assert_eq!(resolve(&pre).unwrap().base, FALLBACK_BASE);
    }
}
