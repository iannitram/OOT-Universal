//! Headless CLI entrypoint for `oot-launcher` (E5).

use std::io::{self, Read};
use std::process::ExitCode;

use oot_contracts::continue_session::State as SessionState;
use oot_launcher::headless::{
    parse_args, parse_nav_script, render_legacy_import_summary, render_state, render_steam_summary,
    resolve_env_defaults, run_headless, HeadlessError,
};

const MAX_STDIN_BYTES: u64 = 1024 * 1024;

/// Runs the headless launcher CLI and maps usage vs runtime failures to exit codes `2` and `1`.
fn main() -> ExitCode {
    match run() {
        Ok(clean) => {
            if clean {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(HeadlessError::Usage(msg)) => {
            eprintln!("{msg}");
            ExitCode::from(2)
        }
        Err(err) => {
            eprintln!("oot-launcher error: {err}");
            ExitCode::from(1)
        }
    }
}

/// Reads a UTF-8 [`Nav`](oot_launcher::Nav) script from `reader`, failing closed above `max_bytes`.
fn read_bounded_script<R: Read>(
    reader: R,
    max_bytes: u64,
) -> Result<Vec<oot_launcher::Nav>, HeadlessError> {
    let mut bytes = Vec::new();
    // Read one byte past `max_bytes` to detect oversized input without buffering unboundedly.
    reader
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| HeadlessError::Usage(format!("failed to read stdin: {e}")))?;
    if bytes.len() as u64 > max_bytes {
        return Err(HeadlessError::Usage(format!(
            "stdin script exceeds {max_bytes} bytes"
        )));
    }
    let text = String::from_utf8(bytes)
        .map_err(|e| HeadlessError::Usage(format!("stdin script is not valid UTF-8: {e}")))?;
    parse_nav_script(&text)
}

/// Parses CLI arguments, optionally reads a stdin nav script, runs headless execution, and prints output.
///
/// Returns `Ok(true)` when no play-session error occurred, or `Ok(false)` when the session failed.
fn run() -> Result<bool, HeadlessError> {
    let mut config = parse_args(std::env::args().skip(1))?;
    resolve_env_defaults(&mut config);
    let script_navs = if config.read_stdin {
        read_bounded_script(io::stdin(), MAX_STDIN_BYTES)?
    } else {
        Vec::new()
    };

    let outcome = run_headless(&config, &script_navs)?;
    if config.print_state {
        print!("{}", render_state(&outcome));
    } else {
        if let Some(import) = &outcome.legacy_import_summary {
            print!("{}", render_legacy_import_summary(import));
        }
        if let Some(steam) = &outcome.steam_summary {
            print!("{}", render_steam_summary(steam));
        }
    }
    let session_failed = matches!(outcome.snapshot.session, SessionState::Failed { .. })
        || outcome
            .session_summary
            .as_ref()
            .is_some_and(|s| s.error.is_some());
    Ok(!session_failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn oversized_stdin_fails_closed() {
        let exact = vec![b'\n'; MAX_STDIN_BYTES as usize];
        assert!(read_bounded_script(Cursor::new(exact), MAX_STDIN_BYTES).is_ok());

        let oversized = vec![b'\n'; MAX_STDIN_BYTES as usize + 1];
        let err = read_bounded_script(Cursor::new(oversized), MAX_STDIN_BYTES).unwrap_err();
        assert!(matches!(err, HeadlessError::Usage(_)));
    }
}
