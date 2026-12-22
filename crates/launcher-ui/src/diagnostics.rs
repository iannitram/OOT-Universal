// SPDX-License-Identifier: GPL-3.0-only
//! UI diagnostics banner state and `M10` redaction helper bridging
//! `oot-launcher` startup crash detection and bug-report export status
//! (`Wave 28.2` / `#480`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Placeholder emitted in place of redacted email address tokens (`M10`).
pub const REDACTED_EMAIL_TOKEN: &str = "<redacted-email>";

/// Returns `true` when `c` can appear inside an unquoted email token.
fn is_email_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '%' | '@')
}

/// Redacts host home/user path prefixes and `@`-email tokens before surfacing
/// diagnostic text in UI labels (`M10`).
pub fn redact_ui_diagnostic(raw: &str) -> String {
    let mut email_clean = String::with_capacity(raw.len());
    let chars: Vec<(usize, char)> = raw.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let (start_byte, ch) = chars[i];
        if !is_email_token_char(ch) {
            email_clean.push(ch);
            i += 1;
            continue;
        }
        let mut j = i;
        while j < chars.len() && is_email_token_char(chars[j].1) {
            j += 1;
        }
        let end_byte = if j < chars.len() {
            chars[j].0
        } else {
            raw.len()
        };
        let token = &raw[start_byte..end_byte];
        if let Some((local, domain)) = token.split_once('@') {
            if !local.is_empty()
                && !domain.is_empty()
                && !domain.contains('@')
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
            {
                email_clean.push_str(REDACTED_EMAIL_TOKEN);
                i = j;
                continue;
            }
        }
        email_clean.push_str(token);
        i = j;
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        oot_launcher::headless::redact_host_home_paths(&email_clean)
    }

    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let mut out = String::with_capacity(email_clean.len());
        let mut rest = email_clean.as_str();
        while !rest.is_empty() {
            let Some((idx, prefix_len, sep)) = find_next_user_home_prefix(rest) else {
                out.push_str(rest);
                break;
            };
            out.push_str(&rest[..idx]);
            let after = &rest[idx + prefix_len..];
            let end = after
                .find(|c: char| {
                    c == sep
                        || c == '/'
                        || c == '\\'
                        || c.is_whitespace()
                        || matches!(c, '\'' | '"' | '`' | '(' | ')' | ',' | ';' | ':')
                })
                .unwrap_or(after.len());
            out.push('~');
            rest = &after[end..];
        }
        out
    }
}

/// Finds the earliest `/home/`, `/Users/`, or `<drive>:\Users\` / `<drive>:/Users/` prefix.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn find_next_user_home_prefix(text: &str) -> Option<(usize, usize, char)> {
    let mut best: Option<(usize, usize, char)> = None;
    for (prefix, sep) in [("/home/", '/'), ("/Users/", '/')] {
        if let Some(idx) = text.find(prefix) {
            if best.is_none_or(|(b, _, _)| idx < b) {
                best = Some((idx, prefix.len(), sep));
            }
        }
    }
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 9 <= bytes.len() {
        if bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
            && bytes[i + 3..i + 8].eq_ignore_ascii_case(b"users")
            && bytes[i + 8] == bytes[i + 2]
            && text.is_char_boundary(i)
        {
            let sep = bytes[i + 2] as char;
            if best.is_none_or(|(b, _, _)| i < b) {
                best = Some((i, 9, sep));
            }
            break;
        }
        i += 1;
    }
    best
}

/// Pure-Rust diagnostic banner state rendered on desktop and mobile shells.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UiDiagnosticsBanner {
    /// Whether the previous session exited abnormally.
    pub previous_crash_detected: bool,
    /// `M10`-redacted summary line for the previous crash, if any.
    pub crash_summary: Option<String>,
    /// `M10`-redacted status message from the most recent bug-report export.
    pub last_export_status: Option<String>,
}

impl UiDiagnosticsBanner {
    /// Creates an empty diagnostic banner with no active alerts.
    pub fn clear() -> Self {
        Self::default()
    }

    /// Populates the banner from a redacted crash summary line.
    pub fn with_previous_crash(mut self, summary: Option<&str>) -> Self {
        self.previous_crash_detected = true;
        self.crash_summary = summary.map(redact_ui_diagnostic);
        self
    }

    /// Updates the latest bug-report export status (`M10`-redacted).
    pub fn set_export_status(&mut self, status: &str) {
        self.last_export_status = Some(redact_ui_diagnostic(status));
    }

    /// Builds a banner from `oot_launcher::headless::diagnostics::PreviousCrashReport`
    /// on desktop targets.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn from_previous_crash_report(
        report: Option<&oot_launcher::headless::PreviousCrashReport>,
    ) -> Self {
        match report {
            Some(r) if r.failed || r.crash_line.is_some() => {
                Self::default().with_previous_crash(r.crash_line.as_deref())
            }
            _ => Self::clear(),
        }
    }
}
