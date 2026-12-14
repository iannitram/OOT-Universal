//! Headless CLI entrypoint for `oot-launcher` (E5).

use std::io::{self, Read};
use std::process::ExitCode;

use oot_contracts::continue_session::State as SessionState;
use oot_launcher::headless::{
    parse_args, parse_nav_script, render_state, run_headless, HeadlessError,
};

const MAX_STDIN_BYTES: u64 = 1024 * 1024;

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

fn run() -> Result<bool, HeadlessError> {
    let config = parse_args(std::env::args().skip(1))?;
    let script_navs = if config.read_stdin {
        let mut buf = String::new();
        io::stdin()
            .take(MAX_STDIN_BYTES)
            .read_to_string(&mut buf)
            .map_err(|e| HeadlessError::Usage(format!("failed to read stdin: {e}")))?;
        parse_nav_script(&buf)?
    } else {
        Vec::new()
    };

    let outcome = run_headless(&config, &script_navs)?;
    if config.print_state {
        print!("{}", render_state(&outcome));
    }
    let session_failed = matches!(outcome.snapshot.session, SessionState::Failed { .. })
        || outcome
            .session_summary
            .as_ref()
            .is_some_and(|s| s.error.is_some());
    Ok(!session_failed)
}
