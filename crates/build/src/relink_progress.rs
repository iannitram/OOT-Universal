//! Pure parser for the progress protocol the pinned `nx2/make_game.py` prints on stdout.
//!
//! The protocol (`nx2/make_game.py` at the ProjectReLink v0.7.9.2 pin) is line based:
//! `@@stage <id> <text>`, `@@progress <0..1>`, `@@times <total> <compile> <previous|-1>`,
//! `@@error <text>` and `@@done <folder>`, plus the `progress <0..1> <text>` lines that
//! `--progress-lines` adds for the launcher's setup step.
//!
//! Rules applied here:
//! - Lines longer than [`MAX_PROGRESS_LINE_BYTES`] are never parsed as protocol; they become
//!   log text, truncated.
//! - Fractions and times must be finite. Fractions are clamped to `0..=1` as the emitter does.
//! - Free text (stage, step, error and log text) is cut at the first path-like word, which
//!   becomes `<path>`; the rest of the text is dropped, because a path may contain spaces.
//!   Any word containing `/` or `\`, or starting with a drive letter, counts as a path.
//!   This is deliberately conservative: a word such as `1/2` is also a cut point. A relative
//!   path whose first component has a space (`My Games/x`) keeps that first component.
//! - `@@done` never carries the folder: the parser does not keep it.
//! - Unknown lines, and known lines with a missing argument (`@@done`, `@@error`)
//!   or the wrong number of fields, are [`ProgressEvent::Log`]. `@@done` accepts any
//!   non-empty folder, spaces included.
//!   The protocol's other lines (`@@plan`, `@@file`, `@@eta`, `@@check`) are log only here.

/// Longest line, in bytes, that is parsed as protocol. Longer lines become truncated log text.
pub const MAX_PROGRESS_LINE_BYTES: usize = 4096;

/// Longest log text kept, in bytes, after truncation on a character boundary.
pub const MAX_LOG_TEXT_BYTES: usize = 512;

/// The four stages the emitter announces with `@@stage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelinkStage {
    Read,
    Lift,
    Compile,
    Finish,
}

/// One parsed line of the progress protocol.
#[derive(Debug, Clone, PartialEq)]
pub enum ProgressEvent {
    /// `@@stage <id> <text>`: a step begins.
    Stage { stage: RelinkStage, text: String },
    /// `@@progress <0..1>`: how far the current step is.
    Progress { fraction: f64 },
    /// `progress <0..1> <text>`: the share of the whole build, with the text the launcher shows.
    Step { fraction: f64, text: String },
    /// `@@error <text>`: the build stopped.
    Error { text: String },
    /// `@@times <total> <compile> <previous|-1>`: finished, with this build's times in seconds.
    Times {
        total_secs: f64,
        compile_secs: f64,
        previous_secs: Option<f64>,
    },
    /// `@@done <folder>`: finished. The folder is deliberately not kept.
    Done,
    /// Any other line, or a malformed protocol line. Text is redacted and bounded.
    Log { text: String },
}

/// Parses one line of the pinned progress protocol. Never fails: anything unrecognised is
/// [`ProgressEvent::Log`].
pub fn parse_progress_line(line: &str) -> ProgressEvent {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.len() > MAX_PROGRESS_LINE_BYTES {
        return log(line);
    }
    if let Some(rest) = line.strip_prefix("@@") {
        return parse_at_line(rest, line);
    }
    if let Some(rest) = line.strip_prefix("progress ") {
        return parse_step_line(rest, line);
    }
    log(line)
}

fn parse_at_line(rest: &str, whole: &str) -> ProgressEvent {
    let (keyword, args) = split_word(rest);
    match keyword {
        "stage" => parse_stage(args.unwrap_or(""), whole),
        "progress" => match args.map(str::split_whitespace) {
            Some(mut words) => match (words.next(), words.next()) {
                (Some(value), None) => match parse_fraction(value) {
                    Some(fraction) => ProgressEvent::Progress { fraction },
                    None => log(whole),
                },
                _ => log(whole),
            },
            None => log(whole),
        },
        "error" => match args {
            Some(text) if !text.is_empty() => ProgressEvent::Error {
                text: redact_and_bound(text),
            },
            _ => log(whole),
        },
        "times" => parse_times(args.unwrap_or(""), whole),
        // The folder may contain spaces, so any non-empty argument is accepted; it is dropped.
        "done" => match args {
            Some(folder) if !folder.is_empty() => ProgressEvent::Done,
            _ => log(whole),
        },
        _ => log(whole),
    }
}

fn parse_stage(args: &str, whole: &str) -> ProgressEvent {
    let (id, text) = split_word(args);
    let stage = match id {
        "read" => RelinkStage::Read,
        "lift" => RelinkStage::Lift,
        "compile" => RelinkStage::Compile,
        "finish" => RelinkStage::Finish,
        _ => return log(whole),
    };
    ProgressEvent::Stage {
        stage,
        text: redact_and_bound(text.unwrap_or("")),
    }
}

fn parse_step_line(rest: &str, whole: &str) -> ProgressEvent {
    let (value, text) = split_word(rest);
    match parse_fraction(value) {
        Some(fraction) => ProgressEvent::Step {
            fraction,
            text: redact_and_bound(text.unwrap_or("")),
        },
        None => log(whole),
    }
}

fn parse_times(args: &str, whole: &str) -> ProgressEvent {
    let words: Vec<&str> = args.split_whitespace().collect();
    let [total, compile, previous] = words.as_slice() else {
        return log(whole);
    };
    let (Some(total_secs), Some(compile_secs)) = (parse_seconds(total), parse_seconds(compile))
    else {
        return log(whole);
    };
    let previous_secs = if *previous == "-1" {
        None
    } else {
        match parse_seconds(previous) {
            Some(value) => Some(value),
            None => return log(whole),
        }
    };
    ProgressEvent::Times {
        total_secs,
        compile_secs,
        previous_secs,
    }
}

/// A finite number in `0..=1`, clamped the way the emitter clamps it.
fn parse_fraction(value: &str) -> Option<f64> {
    value
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 1.0))
}

/// A finite, non-negative number of seconds.
fn parse_seconds(value: &str) -> Option<f64> {
    value
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
}

/// Splits off the first space-separated word. The rest keeps its own spacing.
fn split_word(text: &str) -> (&str, Option<&str>) {
    match text.split_once(' ') {
        Some((word, rest)) => (word, Some(rest)),
        None => (text, None),
    }
}

fn log(line: &str) -> ProgressEvent {
    ProgressEvent::Log {
        text: redact_and_bound(line),
    }
}

/// Keeps the words before the first path-like word, then `<path>`, and drops the rest of the
/// text. A host path can contain spaces, so the words after its first separator cannot be
/// told apart from the path's own tail; dropping them is the only safe cut.
fn redact_and_bound(text: &str) -> String {
    // Cut first, so memory use does not grow with the input. A prefix keeps only text that
    // comes before any later path word, so redaction stays safe.
    let text = truncate_on_char_boundary_str(text, MAX_LOG_TEXT_BYTES);
    let mut kept: Vec<&str> = Vec::new();
    for word in text.split(' ') {
        if is_path_word(word) {
            kept.push(PATH_MARK);
            break;
        }
        kept.push(word);
    }
    truncate_on_char_boundary(&kept.join(" "), MAX_LOG_TEXT_BYTES)
}

const PATH_MARK: &str = "<path>";

fn is_path_word(word: &str) -> bool {
    if word.contains('/') || word.contains('\\') {
        return true;
    }
    let bytes = word.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn truncate_on_char_boundary(text: &str, max_bytes: usize) -> String {
    truncate_on_char_boundary_str(text, max_bytes).to_owned()
}

fn truncate_on_char_boundary_str(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
