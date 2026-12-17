// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
// Copyright (c) 2026 seedds
// Copyright (c) 2026 jhaizhou
// Copyright (c) 2026 LNPANDY and NX2Apple contributors
// Adapted from LNPANDY/NX2Apple frontend/Sources/NXCore/AppSignature.swift at
// 02a1faf68adad8dc86a0c5ed73464816c28f32b9. See licenses/nx2apple-MIT.txt.
//! Bounded `.mobileprovision` CMS envelope scanner, pure-Rust XML property-list
//! extractor, ISO-8601 UTC timestamp parser, and renewal-health classifier.

use std::collections::BTreeMap;
use std::fmt;

/// Canonical embedded provisioning profile filename inside an iOS `.app` bundle.
pub const EMBEDDED_MOBILEPROVISION_NAME: &str = "embedded.mobileprovision";

/// Hard upper bound (`256 KiB`) on `.mobileprovision` input size accepted by the scanner.
pub const MAX_MOBILEPROVISION_BYTES: usize = 256 * 1024;

/// Maximum XML nesting depth accepted while parsing an embedded property list.
pub const MAX_PLIST_NESTING_DEPTH: usize = 16;

/// Seconds per UTC day (`86,400`).
pub const SECONDS_PER_DAY: i64 = 86_400;

/// Threshold (`24 hours`) after which a cached 7-day profile should be refreshed.
pub const FRESH_PROFILE_THRESHOLD_SECS: i64 = 24 * 3_600;

/// Urgent renewal window (`<= 2 days` remaining).
pub const URGENT_RENEWAL_WINDOW_SECS: i64 = 2 * SECONDS_PER_DAY;

/// Free-account proactive renewal window (`<= 7 days` remaining).
pub const RENEW_SOON_WINDOW_SECS: i64 = 7 * SECONDS_PER_DAY;

/// Renewal health state of an Apple `.mobileprovision` profile at a reference timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileRenewalHealth {
    /// More than 7 days remain before expiration.
    Healthy,
    /// Unexpired with `> 2` days and `<= 7` days remaining.
    RenewSoon,
    /// Unexpired with `<= 2` days remaining; re-sign before the next session.
    Urgent,
    /// At or past `ExpirationDate`.
    Expired,
}

/// Extracted metadata from a `.mobileprovision` CMS envelope or decoded XML plist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MobileProvisionProfile {
    /// Provisioning profile `UUID`.
    pub uuid: String,
    /// Human-readable profile `Name`.
    pub name: String,
    /// `TeamIdentifier` array entries.
    pub team_identifiers: Vec<String>,
    /// `ApplicationIdentifierPrefix` array entries.
    pub application_identifier_prefixes: Vec<String>,
    /// Verbatim trimmed `ExpirationDate` ISO-8601 string (`YYYY-MM-DDTHH:MM:SSZ`).
    pub expiration_date: String,
    /// Parsed `ExpirationDate` as Unix epoch seconds (UTC).
    pub expiration_timestamp: i64,
    /// Optional parsed `CreationDate` as Unix epoch seconds (UTC).
    pub creation_timestamp: Option<i64>,
    /// Value of `Entitlements.get-task-allow`.
    pub get_task_allow: bool,
    /// Optional `Entitlements.application-identifier`.
    pub application_identifier: Option<String>,
}

impl MobileProvisionProfile {
    /// Parses a `.mobileprovision` CMS envelope or XML plist within [`MAX_MOBILEPROVISION_BYTES`].
    pub fn parse_from_bytes(data: &[u8]) -> Result<Self, ProvisioningError> {
        parse_plist_profile_xml(scan_cms_embedded_plist_xml(data)?)
    }

    /// Alias for [`Self::parse_from_bytes`] parsing a CMS-wrapped `.mobileprovision` payload.
    pub fn parse_cms_bytes(data: &[u8]) -> Result<Self, ProvisioningError> {
        Self::parse_from_bytes(data)
    }

    /// Returns the primary Apple `TeamIdentifier` if present.
    pub fn primary_team_identifier(&self) -> Option<&str> {
        self.team_identifiers.first().map(String::as_str)
    }

    /// Classifies profile renewal health at `now_unix_secs`.
    pub fn classify_renewal_health(&self, now_unix_secs: i64) -> ProfileRenewalHealth {
        classify_expiration_health(self.expiration_timestamp, now_unix_secs)
    }

    /// Returns remaining seconds before expiration (negative or zero when expired).
    pub fn seconds_remaining(&self, now_unix_secs: i64) -> i64 {
        self.expiration_timestamp.saturating_sub(now_unix_secs)
    }

    /// Returns `true` when expired, missing `CreationDate`, or at least `threshold_secs` old.
    pub fn needs_fresh_profile(&self, now_unix_secs: i64, threshold_secs: i64) -> bool {
        self.expiration_timestamp <= now_unix_secs
            || self
                .creation_timestamp
                .is_none_or(|c| now_unix_secs.saturating_sub(c) >= threshold_secs)
    }

    /// Checks whether this profile matches `bundle_id` and `team_id` (or `embedded_uuid`).
    pub fn matches_app(&self, bundle_id: &str, team_id: &str, embedded_uuid: Option<&str>) -> bool {
        if embedded_uuid.is_some_and(|u| !self.uuid.is_empty() && self.uuid == u) {
            return true;
        }
        if bundle_id.is_empty()
            || (!team_id.is_empty() && !self.team_identifiers.iter().any(|t| t == team_id))
        {
            return false;
        }
        let Some(app_id) = self.application_identifier.as_deref() else {
            return false;
        };
        let suffix = format!(".{team_id}");
        let base = if team_id.is_empty() {
            bundle_id
        } else {
            bundle_id.strip_suffix(&suffix).unwrap_or(bundle_id)
        };
        let candidates = if team_id.is_empty() {
            vec![bundle_id.to_owned()]
        } else {
            vec![base.to_owned(), format!("{base}.{team_id}")]
        };
        let teams: Vec<&str> = if team_id.is_empty() {
            self.team_identifiers.iter().map(String::as_str).collect()
        } else {
            vec![team_id]
        };
        candidates.iter().any(|cand| {
            (teams.is_empty() && app_id == cand)
                || teams.iter().any(|t| app_id == format!("{t}.{cand}"))
        })
    }
}

/// Errors encountered while scanning or decoding a `.mobileprovision` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvisioningError {
    /// Input buffer was empty.
    EmptyInput,
    /// Input exceeded [`MAX_MOBILEPROVISION_BYTES`].
    OversizedProfile {
        /// Actual byte length supplied.
        size: usize,
        /// Configured byte limit.
        limit: usize,
    },
    /// Embedded `<?xml` .. `</plist>` markers could not be located.
    MissingEmbeddedPlist,
    /// Embedded XML slice was not valid UTF-8.
    NonUtf8Plist,
    /// XML structure was malformed or exceeded [`MAX_PLIST_NESTING_DEPTH`].
    MalformedPlistXml(&'static str),
    /// Required top-level plist key was missing or empty.
    MissingRequiredKey(&'static str),
    /// A plist field held an unexpected value type.
    UnexpectedValueType(&'static str),
    /// An ISO-8601 `<date>` string failed validation.
    InvalidIso8601Date(String),
}

impl fmt::Display for ProvisioningError {
    /// Formats a plain-language diagnostic for provisioning profile errors.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => f.write_str("empty provisioning profile"),
            Self::OversizedProfile { size, limit } => {
                write!(f, "profile size {size} exceeds {limit}-byte limit")
            }
            Self::MissingEmbeddedPlist => f.write_str("missing <?xml ... </plist> payload"),
            Self::NonUtf8Plist => f.write_str("non-UTF-8 provisioning plist"),
            Self::MalformedPlistXml(r) => write!(f, "malformed plist XML: {r}"),
            Self::MissingRequiredKey(k) => write!(f, "missing required plist key `{k}`"),
            Self::UnexpectedValueType(k) => write!(f, "unexpected plist type for `{k}`"),
            Self::InvalidIso8601Date(d) => write!(f, "invalid ISO-8601 UTC date `{d}`"),
        }
    }
}

impl std::error::Error for ProvisioningError {}

/// Classifies renewal health given `expiration_unix_secs` and `now_unix_secs`.
pub fn classify_expiration_health(
    expiration_unix_secs: i64,
    now_unix_secs: i64,
) -> ProfileRenewalHealth {
    if expiration_unix_secs <= now_unix_secs {
        ProfileRenewalHealth::Expired
    } else if expiration_unix_secs.saturating_sub(now_unix_secs) <= URGENT_RENEWAL_WINDOW_SECS {
        ProfileRenewalHealth::Urgent
    } else if expiration_unix_secs.saturating_sub(now_unix_secs) <= RENEW_SOON_WINDOW_SECS {
        ProfileRenewalHealth::RenewSoon
    } else {
        ProfileRenewalHealth::Healthy
    }
}

/// Locates the embedded `<?xml` .. `</plist>` UTF-8 slice inside a bounded CMS envelope.
pub fn scan_cms_embedded_plist_xml(data: &[u8]) -> Result<&str, ProvisioningError> {
    if data.is_empty() {
        return Err(ProvisioningError::EmptyInput);
    }
    if data.len() > MAX_MOBILEPROVISION_BYTES {
        return Err(ProvisioningError::OversizedProfile {
            size: data.len(),
            limit: MAX_MOBILEPROVISION_BYTES,
        });
    }
    let start = data
        .windows(5)
        .position(|w| w == b"<?xml")
        .ok_or(ProvisioningError::MissingEmbeddedPlist)?;
    let end_rel = data[start..]
        .windows(8)
        .position(|w| w == b"</plist>")
        .ok_or(ProvisioningError::MissingEmbeddedPlist)?;
    let xml = std::str::from_utf8(&data[start..start + end_rel + 8])
        .map_err(|_| ProvisioningError::NonUtf8Plist)?;
    if !xml.contains("<plist") {
        return Err(ProvisioningError::MalformedPlistXml("missing <plist> tag"));
    }
    Ok(xml)
}

/// Parses an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) into Unix epoch seconds.
pub fn parse_iso8601_utc_timestamp(text: &str) -> Result<i64, ProvisioningError> {
    let s = text.trim();
    let b = s.as_bytes();
    let bad = || ProvisioningError::InvalidIso8601Date(s.to_owned());
    if b.len() != 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
        || !matches!(b[19], b'Z' | b'z')
    {
        return Err(bad());
    }
    let (yr, mo, dy) = (
        i64::from(digits(&b[0..4]).ok_or_else(bad)?),
        digits(&b[5..7]).ok_or_else(bad)?,
        digits(&b[8..10]).ok_or_else(bad)?,
    );
    let (hr, mi, sc) = (
        digits(&b[11..13]).ok_or_else(bad)?,
        digits(&b[14..16]).ok_or_else(bad)?,
        digits(&b[17..19]).ok_or_else(bad)?,
    );
    let max_d = match mo {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (yr % 4 == 0 && yr % 100 != 0) || yr % 400 == 0 => 29,
        2 => 28,
        _ => return Err(bad()),
    };
    if dy == 0 || dy > max_d || hr > 23 || mi > 59 || sc > 59 {
        return Err(bad());
    }
    let y = yr - i64::from(mo <= 2);
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let doy = (153 * (i64::from(mo) + if mo > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(dy) - 1;
    let days = era * 146_097 + (yoe * 365 + yoe / 4 - yoe / 100 + doy) - 719_468;
    Ok(days * SECONDS_PER_DAY + i64::from(hr) * 3_600 + i64::from(mi) * 60 + i64::from(sc))
}

/// Parses an ASCII digit slice into a `u32`.
fn digits(bytes: &[u8]) -> Option<u32> {
    bytes.iter().try_fold(0u32, |acc, &b| {
        b.is_ascii_digit()
            .then(|| acc.checked_mul(10)?.checked_add(u32::from(b - b'0')))
            .flatten()
    })
}

/// Decoded subset of XML property-list values.
enum PlistValue {
    /// `<string>` text.
    Str(String),
    /// `<date>` text.
    Date(String),
    /// `<true/>` or `<false/>`.
    Bool(bool),
    /// `<array>` elements.
    Arr(Vec<PlistValue>),
    /// `<dict>` entries.
    Dict(BTreeMap<String, PlistValue>),
    /// `<data>`, `<integer>`, or `<real>`.
    Other,
}

/// Bounded cursor over UTF-8 XML plist text.
struct XmlCursor<'a> {
    /// Source XML slice.
    src: &'a str,
    /// Current byte index.
    pos: usize,
}

impl<'a> XmlCursor<'a> {
    /// Skips whitespace, comments, XML processing instructions, and `<!DOCTYPE ...>`.
    fn skip_prolog(&mut self) -> Result<(), ProvisioningError> {
        loop {
            let rem = self.src[self.pos..].trim_start_matches(|c: char| c.is_ascii_whitespace());
            self.pos = self.src.len() - rem.len();
            if let Some(rest) = rem.strip_prefix("<!--") {
                let end = rest
                    .find("-->")
                    .ok_or(ProvisioningError::MalformedPlistXml("unterminated comment"))?;
                self.pos += 7 + end;
            } else if let Some(rest) = rem.strip_prefix("<?") {
                let end = rest
                    .find("?>")
                    .ok_or(ProvisioningError::MalformedPlistXml("unterminated PI"))?;
                self.pos += 4 + end;
            } else if rem.starts_with("<!DOCTYPE") || rem.starts_with("<!doctype") {
                let mut depth = 0usize;
                let mut quote = None;
                let mut found = None;
                for (i, b) in rem.bytes().enumerate() {
                    if let Some(q) = quote {
                        if b == q {
                            quote = None;
                        }
                    } else {
                        match b {
                            b'"' | b'\'' => quote = Some(b),
                            b'[' => depth += 1,
                            b']' => depth = depth.saturating_sub(1),
                            b'>' if depth == 0 => {
                                found = Some(i + 1);
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                self.pos +=
                    found.ok_or(ProvisioningError::MalformedPlistXml("unterminated DOCTYPE"))?;
            } else {
                return Ok(());
            }
        }
    }

    /// Reads the next `<tag>` or `</tag>`, returning `(name, is_closing, is_self_closing)`.
    fn next_tag(&mut self) -> Result<(&'a str, bool, bool), ProvisioningError> {
        self.skip_prolog()?;
        let rem = &self.src[self.pos..];
        if !rem.starts_with('<') {
            return Err(ProvisioningError::MalformedPlistXml("expected `<`"));
        }
        let gt = rem
            .find('>')
            .ok_or(ProvisioningError::MalformedPlistXml("unclosed tag"))?;
        let inner = rem[1..gt].trim();
        self.pos += gt + 1;
        if let Some(closed) = inner.strip_prefix('/') {
            let name = closed.trim();
            return (!name.is_empty())
                .then_some((name, true, false))
                .ok_or(ProvisioningError::MalformedPlistXml("empty closing tag"));
        }
        let (body, self_close) = match inner.strip_suffix('/') {
            Some(s) => (s.trim(), true),
            None => (inner, false),
        };
        let name = body
            .split(|c: char| c.is_ascii_whitespace())
            .next()
            .unwrap_or("");
        (!name.is_empty())
            .then_some((name, false, self_close))
            .ok_or(ProvisioningError::MalformedPlistXml("empty tag name"))
    }

    /// Reads scalar element text up to `</tag>` and decodes XML character entities.
    fn read_text(&mut self, tag: &str) -> Result<String, ProvisioningError> {
        let mut out = String::new();
        loop {
            let rem = &self.src[self.pos..];
            if let Some(after_cdata) = rem.strip_prefix("<![CDATA[") {
                let end = after_cdata
                    .find("]]>")
                    .ok_or(ProvisioningError::MalformedPlistXml("unterminated CDATA"))?;
                out.push_str(&after_cdata[..end]);
                self.pos += 12 + end;
            } else if let Some(after_comment) = rem.strip_prefix("<!--") {
                let end = after_comment
                    .find("-->")
                    .ok_or(ProvisioningError::MalformedPlistXml("unterminated comment"))?;
                self.pos += 7 + end;
            } else if let Some(lt) = rem.find('<') {
                if lt > 0 {
                    out.push_str(&decode_entities(&rem[..lt])?);
                    self.pos += lt;
                    continue;
                }
                let gt = rem
                    .find('>')
                    .ok_or(ProvisioningError::MalformedPlistXml("unclosed tag"))?;
                if rem[1..gt]
                    .trim()
                    .strip_prefix('/')
                    .is_some_and(|n| n.trim() == tag)
                {
                    self.pos += gt + 1;
                    return Ok(out);
                }
                return Err(ProvisioningError::MalformedPlistXml(
                    "unexpected nested element",
                ));
            } else {
                return Err(ProvisioningError::MalformedPlistXml("unterminated element"));
            }
        }
    }

    /// Recursively parses one plist value up to [`MAX_PLIST_NESTING_DEPTH`].
    fn parse_val(&mut self, depth: usize) -> Result<PlistValue, ProvisioningError> {
        if depth > MAX_PLIST_NESTING_DEPTH {
            return Err(ProvisioningError::MalformedPlistXml(
                "nesting depth exceeded",
            ));
        }
        let (tag, closing, self_close) = self.next_tag()?;
        if closing {
            return Err(ProvisioningError::MalformedPlistXml(
                "unexpected closing tag",
            ));
        }
        match tag {
            "true" | "false" => {
                if !self_close {
                    let _ = self.read_text(tag)?;
                }
                Ok(PlistValue::Bool(tag == "true"))
            }
            "string" => Ok(PlistValue::Str(if self_close {
                String::new()
            } else {
                self.read_text("string")?
            })),
            "date" => Ok(PlistValue::Date(if self_close {
                String::new()
            } else {
                self.read_text("date")?
            })),
            "data" | "integer" | "real" => {
                if !self_close {
                    let _ = self.read_text(tag)?;
                }
                Ok(PlistValue::Other)
            }
            "array" if self_close => Ok(PlistValue::Arr(Vec::new())),
            "array" => {
                let mut items = Vec::new();
                loop {
                    self.skip_prolog()?;
                    if self.src[self.pos..].starts_with("</array") {
                        let (ctag, cclose, _) = self.next_tag()?;
                        if !cclose || ctag != "array" {
                            return Err(ProvisioningError::MalformedPlistXml("expected </array>"));
                        }
                        return Ok(PlistValue::Arr(items));
                    }
                    items.push(self.parse_val(depth + 1)?);
                }
            }
            "dict" if self_close => Ok(PlistValue::Dict(BTreeMap::new())),
            "dict" => {
                let mut map = BTreeMap::new();
                loop {
                    self.skip_prolog()?;
                    if self.src[self.pos..].starts_with("</dict") {
                        let (ctag, cclose, _) = self.next_tag()?;
                        if !cclose || ctag != "dict" {
                            return Err(ProvisioningError::MalformedPlistXml("expected </dict>"));
                        }
                        return Ok(PlistValue::Dict(map));
                    }
                    let (ktag, kclose, kself) = self.next_tag()?;
                    if kclose || ktag != "key" {
                        return Err(ProvisioningError::MalformedPlistXml("expected <key>"));
                    }
                    let k = if kself {
                        String::new()
                    } else {
                        self.read_text("key")?
                    };
                    map.insert(k, self.parse_val(depth + 1)?);
                }
            }
            _ => Err(ProvisioningError::MalformedPlistXml(
                "unsupported plist tag",
            )),
        }
    }
}

/// Decodes XML predefined and numeric character entities.
fn decode_entities(input: &str) -> Result<String, ProvisioningError> {
    if !input.contains('&') {
        return Ok(input.to_owned());
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let semi = after
            .find(';')
            .ok_or(ProvisioningError::MalformedPlistXml("unterminated entity"))?;
        let ent = &after[..semi];
        let ch = match ent {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "apos" => '\'',
            "quot" => '"',
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or(ProvisioningError::MalformedPlistXml("bad hex entity"))?
            }
            _ if ent.starts_with('#') => ent[1..]
                .parse::<u32>()
                .ok()
                .and_then(char::from_u32)
                .ok_or(ProvisioningError::MalformedPlistXml("bad numeric entity"))?,
            _ => return Err(ProvisioningError::MalformedPlistXml("unknown XML entity")),
        };
        out.push(ch);
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Decodes root `<plist><dict>...</dict></plist>` into a [`MobileProvisionProfile`].
fn parse_plist_profile_xml(xml: &str) -> Result<MobileProvisionProfile, ProvisioningError> {
    let mut cur = XmlCursor { src: xml, pos: 0 };
    let (ptag, pclose, pself) = cur.next_tag()?;
    if pclose || pself || ptag != "plist" {
        return Err(ProvisioningError::MalformedPlistXml("expected <plist>"));
    }
    let PlistValue::Dict(dict) = cur.parse_val(0)? else {
        return Err(ProvisioningError::MalformedPlistXml("root must be <dict>"));
    };
    let (etag, eclose, _) = cur.next_tag()?;
    if !eclose || etag != "plist" {
        return Err(ProvisioningError::MalformedPlistXml("expected </plist>"));
    }

    let req_str = |k: &'static str| match dict.get(k) {
        Some(PlistValue::Str(s)) if !s.trim().is_empty() => Ok(s.trim().to_owned()),
        Some(PlistValue::Str(_)) | None => Err(ProvisioningError::MissingRequiredKey(k)),
        Some(_) => Err(ProvisioningError::UnexpectedValueType(k)),
    };
    let req_list = |k: &'static str| match dict.get(k) {
        Some(PlistValue::Arr(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let PlistValue::Str(s) = item else {
                    return Err(ProvisioningError::UnexpectedValueType(k));
                };
                if !s.trim().is_empty() {
                    out.push(s.trim().to_owned());
                }
            }
            (!out.is_empty())
                .then_some(out)
                .ok_or(ProvisioningError::MissingRequiredKey(k))
        }
        None => Err(ProvisioningError::MissingRequiredKey(k)),
        Some(_) => Err(ProvisioningError::UnexpectedValueType(k)),
    };

    let expiration_date = match dict.get("ExpirationDate") {
        Some(PlistValue::Date(s) | PlistValue::Str(s)) => s.trim().to_owned(),
        None => return Err(ProvisioningError::MissingRequiredKey("ExpirationDate")),
        Some(_) => return Err(ProvisioningError::UnexpectedValueType("ExpirationDate")),
    };
    let expiration_timestamp = parse_iso8601_utc_timestamp(&expiration_date)?;
    let creation_timestamp = match dict.get("CreationDate") {
        Some(PlistValue::Date(s) | PlistValue::Str(s)) => Some(parse_iso8601_utc_timestamp(s)?),
        None => None,
        Some(_) => return Err(ProvisioningError::UnexpectedValueType("CreationDate")),
    };
    let (get_task_allow, application_identifier) = match dict.get("Entitlements") {
        Some(PlistValue::Dict(ent)) => {
            let allow = match ent.get("get-task-allow") {
                Some(PlistValue::Bool(b)) => *b,
                None => false,
                Some(_) => return Err(ProvisioningError::UnexpectedValueType("get-task-allow")),
            };
            let app_id = match ent.get("application-identifier") {
                Some(PlistValue::Str(s)) if !s.trim().is_empty() => Some(s.trim().to_owned()),
                None | Some(PlistValue::Str(_)) => None,
                Some(_) => {
                    return Err(ProvisioningError::UnexpectedValueType(
                        "application-identifier",
                    ))
                }
            };
            (allow, app_id)
        }
        None => (false, None),
        Some(_) => return Err(ProvisioningError::UnexpectedValueType("Entitlements")),
    };

    Ok(MobileProvisionProfile {
        uuid: req_str("UUID")?,
        name: req_str("Name")?,
        team_identifiers: req_list("TeamIdentifier")?,
        application_identifier_prefixes: req_list("ApplicationIdentifierPrefix")?,
        expiration_date,
        expiration_timestamp,
        creation_timestamp,
        get_task_allow,
        application_identifier,
    })
}
