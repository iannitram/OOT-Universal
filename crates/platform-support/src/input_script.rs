// SPDX-License-Identifier: MIT
//! Scripted controller input for unattended play tests.
//!
//! Adapted from `iannitram/universal-libs` `crates/universal-core/src/input_script.rs`
//! (commits `d751b0db5852f7a4e5aa3c204b32a0676e1d0ae0` and
//! `5695238342ae949d198a9d0b67d0baebbaf38d6b`, MIT).
//!
//! # Format
//!
//! One step per line, executed sequentially from script start:
//!
//! ```text
//! # walk forward, tap A, wait
//! hold W 1.5
//! press A
//! wait 2
//! ```
//!
//! - Verbs are `hold <key> <secs>`, `press <key>`, and `wait <secs>` (case-insensitive).
//! - `#` starts a comment on its own line or after a step. Blank lines, CRLF line
//!   endings, and a leading UTF-8 BOM are accepted.
//! - Seconds are finite non-negative decimal values; `hold` of `0` seconds is rejected.
//! - Key names are preserved verbatim for the caller's button/stick mapping layer.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt;
use std::time::Duration;

/// How long a `press` step holds its key down.
pub const PRESS_TIME: Duration = Duration::from_millis(100);

/// How long a `press` step keeps its key released before the next step so two
/// consecutive presses of the same key read as distinct taps.
pub const RELEASE_TIME: Duration = Duration::from_millis(100);

/// One parsed line of an input script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// `hold <key> <secs>`: holds `key` down for `time`.
    Hold {
        /// Key or combined action name from the script.
        key: String,
        /// Hold duration.
        time: Duration,
    },
    /// `press <key>`: holds `key` down for [`PRESS_TIME`], then up for [`RELEASE_TIME`].
    Press {
        /// Key or combined action name from the script.
        key: String,
    },
    /// `wait <secs>`: holds nothing for `time`.
    Wait {
        /// Wait duration.
        time: Duration,
    },
}

/// Active input action during a span in [`timeline`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Action produced by a [`Step::Hold`] step.
    Hold(String),
    /// Action produced by a [`Step::Press`] step.
    Press(String),
}

impl Action {
    /// Returns the key name as written in the script.
    pub fn key(&self) -> &str {
        match self {
            Action::Hold(k) | Action::Press(k) => k,
        }
    }
}

/// Reason a script line was rejected by [`parse`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The leading verb is not `hold`, `press`, or `wait`.
    UnknownVerb(String),
    /// `hold` or `press` is missing its key name.
    MissingKey,
    /// `hold` or `wait` is missing its duration in seconds.
    MissingDuration,
    /// Duration text is not a valid finite decimal number within `Duration` range.
    BadDuration(String),
    /// Duration is negative.
    NegativeDuration(String),
    /// `hold` duration is `0` seconds.
    ZeroHold,
    /// Unexpected extra tokens follow the step.
    ExtraWords(String),
}

/// Parse error carrying the 1-indexed line number and [`Problem`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptError {
    /// 1-indexed line number where the error occurred.
    pub line: usize,
    /// Specific parse problem on that line.
    pub problem: Problem,
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "input script line {}: ", self.line)?;
        match &self.problem {
            Problem::UnknownVerb(v) => {
                write!(f, "unknown step `{v}` (use hold, press or wait)")
            }
            Problem::MissingKey => write!(f, "missing the key name"),
            Problem::MissingDuration => write!(f, "missing the seconds"),
            Problem::BadDuration(s) => write!(f, "`{s}` is not a number of seconds"),
            Problem::NegativeDuration(s) => write!(f, "`{s}` seconds is below zero"),
            Problem::ZeroHold => write!(f, "a hold of 0 seconds is never seen"),
            Problem::ExtraWords(s) => write!(f, "unexpected `{s}` after the step"),
        }
    }
}

impl std::error::Error for ScriptError {}

/// Parses an input script, stopping at the first invalid line.
pub fn parse(text: &str) -> Result<Vec<Step>, ScriptError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut steps = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = i + 1;
        let code = raw.split_once('#').map_or(raw, |(code, _)| code);
        let mut words = code.split_whitespace();
        let Some(verb) = words.next() else {
            continue;
        };
        let err = |problem| ScriptError { line, problem };
        let step = match verb.to_ascii_lowercase().as_str() {
            "hold" => {
                let key = words.next().ok_or_else(|| err(Problem::MissingKey))?;
                let time = seconds(words.next()).map_err(err)?;
                if time.is_zero() {
                    return Err(err(Problem::ZeroHold));
                }
                Step::Hold {
                    key: key.to_owned(),
                    time,
                }
            }
            "press" => {
                let key = words.next().ok_or_else(|| err(Problem::MissingKey))?;
                Step::Press {
                    key: key.to_owned(),
                }
            }
            "wait" => Step::Wait {
                time: seconds(words.next()).map_err(err)?,
            },
            _ => return Err(err(Problem::UnknownVerb(verb.to_owned()))),
        };
        let rest: Vec<&str> = words.collect();
        if !rest.is_empty() {
            return Err(err(Problem::ExtraWords(rest.join(" "))));
        }
        steps.push(step);
    }
    Ok(steps)
}

fn seconds(word: Option<&str>) -> Result<Duration, Problem> {
    let word = word.ok_or(Problem::MissingDuration)?;
    let value: f64 = word
        .parse()
        .map_err(|_| Problem::BadDuration(word.to_owned()))?;
    if value < 0.0 {
        return Err(Problem::NegativeDuration(word.to_owned()));
    }
    Duration::try_from_secs_f64(value).map_err(|_| Problem::BadDuration(word.to_owned()))
}

/// Expands `steps` into non-overlapping `(start, end, action)` spans in script order.
///
/// Each span is active for `start <= t < end`. Arithmetic saturates at
/// [`Duration::MAX`] so extreme scripts cannot overflow or panic.
pub fn timeline(steps: &[Step]) -> Vec<(Duration, Duration, Action)> {
    let mut at = Duration::ZERO;
    let mut spans = Vec::new();
    for step in steps {
        match step {
            Step::Hold { key, time } => {
                let end = at.saturating_add(*time);
                spans.push((at, end, Action::Hold(key.clone())));
                at = end;
            }
            Step::Press { key } => {
                spans.push((
                    at,
                    at.saturating_add(PRESS_TIME),
                    Action::Press(key.clone()),
                ));
                at = at.saturating_add(PRESS_TIME.saturating_add(RELEASE_TIME));
            }
            Step::Wait { time } => at = at.saturating_add(*time),
        }
    }
    spans
}

/// Returns total script duration including press releases and waits, saturating
/// at [`Duration::MAX`].
pub fn length(steps: &[Step]) -> Duration {
    steps
        .iter()
        .map(|s| match s {
            Step::Hold { time, .. } | Step::Wait { time } => *time,
            Step::Press { .. } => PRESS_TIME.saturating_add(RELEASE_TIME),
        })
        .fold(Duration::ZERO, Duration::saturating_add)
}

/// Returns all key names active at elapsed timestamp `t`.
pub fn keys_down(timeline: &[(Duration, Duration, Action)], t: Duration) -> Vec<&str> {
    timeline
        .iter()
        .filter(|(start, end, _)| *start <= t && t < *end)
        .map(|(_, _, action)| action.key())
        .collect()
}

/// Returns a display-safe basename so startup logs never leak host parent paths (`M10`).
fn display_name(name: &str) -> &str {
    name.rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(name)
}

/// Formats the startup log line describing whether an input script is active.
///
/// Only the trailing basename of `path` is included so host directory prefixes
/// are never leaked into logs (`M10`).
pub fn summary(path: Option<&str>, steps: &[Step]) -> String {
    match path {
        None => "input script: off".to_owned(),
        Some(p) => format!(
            "input script: on, {}, {} steps over {:.2} s",
            display_name(p),
            steps.len(),
            length(steps).as_secs_f64()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn small_script_gives_the_expected_timeline() {
        let steps = parse("hold W 1.5\npress A\nwait 2\npress A\n").unwrap();
        assert_eq!(
            steps,
            vec![
                Step::Hold {
                    key: "W".into(),
                    time: ms(1500)
                },
                Step::Press { key: "A".into() },
                Step::Wait { time: ms(2000) },
                Step::Press { key: "A".into() },
            ]
        );
        assert_eq!(
            timeline(&steps),
            vec![
                (ms(0), ms(1500), Action::Hold("W".into())),
                (ms(1500), ms(1600), Action::Press("A".into())),
                (ms(3700), ms(3800), Action::Press("A".into())),
            ]
        );
        assert_eq!(length(&steps), ms(3900));
    }

    #[test]
    fn keys_down_reads_like_a_controller() {
        let tl = timeline(&parse("hold LEFT 1\npress A\npress A").unwrap());
        assert_eq!(keys_down(&tl, ms(0)), vec!["LEFT"]);
        assert_eq!(keys_down(&tl, ms(999)), vec!["LEFT"]);
        assert_eq!(keys_down(&tl, ms(1000)), vec!["A"]);
        assert!(keys_down(&tl, ms(1150)).is_empty());
        assert_eq!(keys_down(&tl, ms(1200)), vec!["A"]);
        assert!(keys_down(&tl, ms(5000)).is_empty());
    }

    #[test]
    fn comments_blank_lines_and_windows_endings() {
        let text = "\u{feff}# opening\r\n\r\n  HOLD  W 0.5  # walk\r\nPress A\r\n#done\r\n";
        assert_eq!(
            parse(text).unwrap(),
            vec![
                Step::Hold {
                    key: "W".into(),
                    time: ms(500)
                },
                Step::Press { key: "A".into() },
            ]
        );
        assert_eq!(parse("").unwrap(), vec![]);
        assert_eq!(parse("# only a comment\n\n").unwrap(), vec![]);
    }

    #[test]
    fn key_names_are_kept_as_written() {
        let steps = parse("press zl\npress RUN_JUMP").unwrap();
        let tl = timeline(&steps);
        assert_eq!(tl[0].2.key(), "zl");
        assert_eq!(tl[1].2.key(), "RUN_JUMP");
    }

    fn error(text: &str) -> ScriptError {
        parse(text).unwrap_err()
    }

    #[test]
    fn errors_name_the_line() {
        let e = error("hold W 1\n\n# fine so far\njump A\n");
        assert_eq!(e.line, 4);
        assert_eq!(e.problem, Problem::UnknownVerb("jump".into()));
        assert_eq!(
            e.to_string(),
            "input script line 4: unknown step `jump` (use hold, press or wait)"
        );

        assert_eq!(error("wait 1\nhold W").problem, Problem::MissingDuration);
        assert_eq!(error("wait 1\nhold W").line, 2);
        assert_eq!(error("wait").problem, Problem::MissingDuration);
        assert_eq!(error("press").problem, Problem::MissingKey);
        assert_eq!(error("hold").problem, Problem::MissingKey);
        assert_eq!(
            error("wait -1").problem,
            Problem::NegativeDuration("-1".into())
        );
        assert_eq!(
            error("hold A -0.5").problem,
            Problem::NegativeDuration("-0.5".into())
        );
        assert_eq!(
            error("wait soon").problem,
            Problem::BadDuration("soon".into())
        );
        assert_eq!(
            error("wait NaN").problem,
            Problem::BadDuration("NaN".into())
        );
        assert_eq!(
            error("wait inf").problem,
            Problem::BadDuration("inf".into())
        );
        assert_eq!(
            error("wait 1e30").problem,
            Problem::BadDuration("1e30".into())
        );
        assert_eq!(error("hold A 0").problem, Problem::ZeroHold);
        assert_eq!(error("press A B").problem, Problem::ExtraWords("B".into()));
        assert_eq!(
            error("hold A 1 2 3").problem,
            Problem::ExtraWords("2 3".into())
        );
    }

    #[test]
    fn zero_wait_is_allowed() {
        assert_eq!(
            parse("wait 0").unwrap(),
            vec![Step::Wait {
                time: Duration::ZERO
            }]
        );
    }

    #[test]
    fn huge_waits_saturate_instead_of_panicking() {
        let steps = parse("wait 1e19\nwait 1e19\npress A").unwrap();
        assert_eq!(length(&steps), Duration::MAX);
        assert_eq!(timeline(&steps)[0].0, Duration::MAX);
    }

    #[test]
    fn summary_redacts_parent_directories() {
        assert_eq!(summary(None, &[]), "input script: off");
        let steps = parse("hold W 1.5\npress A").unwrap();
        assert_eq!(
            summary(Some("walk.txt"), &steps),
            "input script: on, walk.txt, 2 steps over 1.70 s"
        );
        assert_eq!(
            summary(Some("some/nested/dir/walk.txt"), &steps),
            "input script: on, walk.txt, 2 steps over 1.70 s"
        );
        assert_eq!(
            summary(Some(r"C:\scripts\walk.txt"), &steps),
            "input script: on, walk.txt, 2 steps over 1.70 s"
        );
    }
}
