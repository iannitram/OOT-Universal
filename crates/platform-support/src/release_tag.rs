//! Release tag parsing, prerelease-aware comparison, and update-check gating.
//!
//! Adapted from `pixl27/ProjectReLink` (`hos_update.c`, commits
//! `3ad0178f8febfa24ba17f3e79eb346f512c871da` and
//! `54c76d55c8182a9eaca0db82a12c438842236038`, GPL-3.0).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Environment variable that disables automatic release update checks (`R11`).
pub const NO_UPDATE_CHECK_ENV: &str = "RELINK_NO_UPDATE_CHECK";

/// Maximum numeric dot-separated segments supported by [`parse_release_tag`].
pub const MAX_TAG_SEGMENTS: usize = 4;

/// Parsed numeric release tag with optional trailing suffix (e.g. `-rc1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedReleaseTag<'a> {
    /// Up to [`MAX_TAG_SEGMENTS`] numeric version components.
    pub segments: Vec<u64>,
    /// Optional trailing suffix (for example `"-rc1"`), empty for final releases.
    pub suffix: &'a str,
}

/// Parses a leading numeric tag with an optional `v`/`V` prefix and up to 4
/// dot-separated numeric segments.
///
/// Returns `None` if the tag does not begin with a digit (after optional `v`/`V`)
/// or if any numeric component overflows `u64`.
pub fn parse_release_tag(raw: &str) -> Option<ParsedReleaseTag<'_>> {
    let mut rest = raw
        .strip_prefix('v')
        .or_else(|| raw.strip_prefix('V'))
        .unwrap_or(raw);
    let first = rest.as_bytes().first().copied()?;
    if !first.is_ascii_digit() {
        return None;
    }

    let mut segments = Vec::with_capacity(MAX_TAG_SEGMENTS);
    loop {
        let mut value = 0u64;
        let bytes = rest.as_bytes();
        let mut consumed = 0usize;
        while let Some(&b) = bytes.get(consumed) {
            if !b.is_ascii_digit() {
                break;
            }
            value = value.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
            consumed += 1;
        }
        segments.push(value);
        rest = rest.get(consumed..)?;
        let next_is_dot_digit = rest.as_bytes().first() == Some(&b'.')
            && rest.as_bytes().get(1).is_some_and(|b| b.is_ascii_digit());
        if next_is_dot_digit && segments.len() < MAX_TAG_SEGMENTS {
            rest = rest.get(1..)?;
        } else {
            break;
        }
    }

    Some(ParsedReleaseTag {
        segments,
        suffix: rest,
    })
}

/// Returns `true` if `candidate` is strictly newer than `current`.
///
/// Behavior matches ProjectReLink's `tag_newer`:
/// - Optional leading `v`/`V` is ignored.
/// - Non-numeric tags (e.g. `"nightly"`) compare as newer whenever they differ
///   from the other tag.
/// - Numeric dot-separated segments are compared numerically; when all shared
///   segments are equal, the tag with more numeric segments is newer
///   (`v0.7.9.5` > `v0.7.9`).
/// - When segments match identically, a tag without a suffix (final release) is
///   newer than one with a suffix (`v0.7.9.5` > `v0.7.9.5-rc1`), and two
///   suffixed tags are ordered lexicographically (`-rc2` > `-rc1`).
pub fn is_release_tag_newer(current: &str, candidate: &str) -> bool {
    let (Some(cand), Some(curr)) = (parse_release_tag(candidate), parse_release_tag(current))
    else {
        return candidate != current;
    };

    let shared = cand.segments.len().min(curr.segments.len());
    for i in 0..shared {
        let a = cand.segments.get(i).copied().unwrap_or(0);
        let b = curr.segments.get(i).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }

    if cand.segments.len() != curr.segments.len() {
        return cand.segments.len() > curr.segments.len();
    }

    match (cand.suffix.is_empty(), curr.suffix.is_empty()) {
        (true, false) => true,
        (false, true) => false,
        _ => cand.suffix > curr.suffix,
    }
}

/// Returns whether update checks should run given an environment lookup closure.
///
/// Honors `R11`: when `RELINK_NO_UPDATE_CHECK` is set to `"1"`, update checks
/// are disabled and this returns `false`.
pub fn should_check_for_updates<F>(env_lookup: F) -> bool
where
    F: FnOnce(&str) -> Option<String>,
{
    env_lookup(NO_UPDATE_CHECK_ENV).as_deref() != Some("1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_project_relink_16_pair_matrix() {
        // (candidate/latest, current, want_newer)
        let cases = [
            ("v0.7.9.5", "v0.7.9.4", true),
            ("v0.8.0", "v0.7.9.5", true),
            ("v1.0", "v0.9.9.9", true),
            ("v0.7.10", "v0.7.9.5", true),
            ("v0.7.9.4", "v0.7.9.5", false),
            ("v0.7.9", "v0.7.10", false),
            ("v0.6.0", "v0.7.0", false),
            ("v0.7.9.5", "v0.7.9.5", false),
            ("v0.7.9.5", "v0.7.9", true),
            ("v0.7.9", "v0.7.9.5", false),
            ("v0.7.9.5", "v0.7.9.5-rc1", true),
            ("v0.7.9.5-rc1", "v0.7.9.5", false),
            ("v0.7.9.5-rc2", "v0.7.9.5-rc1", true),
            ("0.7.9.5", "v0.7.9.4", true),
            ("nightly", "v0.7.9.5", true),
            ("nightly", "nightly", false),
        ];
        for (latest, current, want_newer) in cases {
            assert_eq!(
                is_release_tag_newer(current, latest),
                want_newer,
                "latest={latest} current={current}"
            );
        }
    }

    #[test]
    fn four_segment_prerelease_and_caps() {
        assert!(is_release_tag_newer("v1.2.3.4-rc1", "v1.2.3.4-rc2"));
        assert!(is_release_tag_newer("v1.2.3.4-rc9", "v1.2.3.4"));
        assert!(!is_release_tag_newer("v1.2.3.4", "v1.2.3.4-rc9"));
        assert!(is_release_tag_newer("V1.2.3.4", "v1.2.3.5"));

        // 5th numeric segment stays in suffix after MAX_TAG_SEGMENTS.
        let parsed = parse_release_tag("v1.2.3.4.5").expect("parsed");
        assert_eq!(parsed.segments, vec![1, 2, 3, 4]);
        assert_eq!(parsed.suffix, ".5");
    }

    #[test]
    fn honors_relink_no_update_check_env() {
        assert!(!should_check_for_updates(|k| {
            assert_eq!(k, NO_UPDATE_CHECK_ENV);
            Some("1".to_owned())
        }));
        assert!(should_check_for_updates(|_| Some("0".to_owned())));
        assert!(should_check_for_updates(|_| None));
    }
}
