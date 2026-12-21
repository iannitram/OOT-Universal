//! `oot-steam register|unregister|status`: manage the launcher's non-Steam
//! shortcut and artwork under an explicit Steam root.
//!
//! There is deliberately no default Steam root: every run names one, so a
//! test or script can only touch the tree it was pointed at.

use std::{path::PathBuf, process::ExitCode};

use oot_steam::{
    register,
    running::{close_steam_remediation, CompatSteamProbe, RunningError},
    status, unregister, FsSteamProbe, RegisterError, Registration, ShortcutState, SteamProbe,
    APP_NAME,
};

const USAGE: &str = "usage: oot-steam <register|unregister|status> --steam-root DIR --exe PATH \
[--home DIR] [--user ID] [--allow-running] [--compat-probe] [--check-game-mode] [--launch-arg ARG]...";

struct Args {
    command: String,
    steam_root: PathBuf,
    exe: PathBuf,
    home: Option<PathBuf>,
    user: Option<u32>,
    allow_running: bool,
    compat_probe: bool,
    check_game_mode: bool,
    launch_args: Vec<String>,
}

/// Parses `oot-steam` subcommand (`register`, `unregister`, `status`) and CLI flags.
fn parse(mut raw: impl Iterator<Item = String>) -> Result<Args, String> {
    let command = raw.next().ok_or("missing command")?;
    if !matches!(command.as_str(), "register" | "unregister" | "status") {
        return Err(format!("unknown command `{command}`"));
    }
    let (mut steam_root, mut exe, mut home, mut user) = (None, None, None, None);
    let (mut allow_running, mut compat_probe, mut check_game_mode, mut launch_args) =
        (false, false, false, Vec::new());
    while let Some(flag) = raw.next() {
        let mut value = |name: &str| raw.next().ok_or(format!("{name} needs a value"));
        match flag.as_str() {
            "--steam-root" => steam_root = Some(PathBuf::from(value("--steam-root")?)),
            "--exe" => exe = Some(PathBuf::from(value("--exe")?)),
            "--home" => home = Some(PathBuf::from(value("--home")?)),
            "--user" => {
                let id = value("--user")?;
                user = Some(id.parse().map_err(|_| format!("bad --user `{id}`"))?);
            }
            "--launch-arg" => launch_args.push(value("--launch-arg")?),
            "--allow-running" => allow_running = true,
            "--compat-probe" => compat_probe = true,
            "--check-game-mode" => check_game_mode = true,
            other => return Err(format!("unknown option `{other}`")),
        }
    }
    Ok(Args {
        command,
        steam_root: steam_root.ok_or("--steam-root is required")?,
        exe: exe.ok_or("--exe is required")?,
        home,
        user,
        allow_running,
        compat_probe,
        check_game_mode,
        launch_args,
    })
}

/// Formats a [`RegisterError`], appending `vdf_compat` close-Steam remediation when applicable.
fn format_register_error(err: RegisterError) -> String {
    if matches!(err, RegisterError::Running(RunningError::SteamRunning)) {
        format!("{err}. {}", close_steam_remediation())
    } else {
        err.to_string()
    }
}

/// Executes the requested `oot-steam` subcommand against an explicit `--steam-root`.
fn run(args: Args) -> Result<(), String> {
    let probe: Box<dyn SteamProbe> = if args.compat_probe {
        Box::new(CompatSteamProbe::for_host())
    } else {
        let home = args
            .home
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .ok_or("--home is required when HOME is unset")?;
        Box::new(FsSteamProbe::for_home(home))
    };
    let mut registration = Registration::new(args.steam_root, args.exe);
    registration.user = args.user;
    for arg in args.launch_args {
        registration.spec.launch_options = registration.spec.launch_options.with_arg(arg);
    }
    println!("app_name: {APP_NAME}");
    match args.command.as_str() {
        "register" => {
            let report = register(&registration, probe.as_ref(), args.allow_running)
                .map_err(format_register_error)?;
            println!("app_id: {}", report.app_id);
            println!("game_id: {}", report.game_id);
            println!("launch_uri: {}", report.launch_uri());
            println!("restart_required: {}", report.restart_required);
            for user in report.users {
                println!(
                    "user {}: {:?}, {} artwork files",
                    user.user_id,
                    user.action,
                    user.artwork.len()
                );
            }
        }
        "unregister" => {
            let report = unregister(&registration, probe.as_ref(), args.allow_running)
                .map_err(format_register_error)?;
            println!("app_id: {}", report.app_id);
            println!("game_id: {}", report.game_id);
            println!("launch_uri: {}", report.launch_uri());
            println!("restart_required: {}", report.restart_required);
            for user in report.users {
                println!(
                    "user {}: removed {} shortcut(s), {} artwork files",
                    user.user_id,
                    user.removed,
                    user.artwork_removed.len()
                );
            }
        }
        _ => {
            let report = status(&registration, probe.as_ref()).map_err(format_register_error)?;
            println!("app_id: {}", report.app_id);
            println!("game_id: {}", report.game_id);
            println!("launch_uri: {}", report.launch_uri());
            println!("steam_running: {}", report.steam_running);
            if args.check_game_mode {
                println!("game_mode: {}", oot_steam::vdf_compat::in_game_mode());
            }
            for user in report.users {
                let state = match user.state {
                    ShortcutState::Absent => "absent",
                    ShortcutState::Registered => "registered",
                    ShortcutState::Outdated => "outdated",
                };
                println!(
                    "user {}: {state}, artwork {}",
                    user.user_id,
                    if user.artwork_complete {
                        "complete"
                    } else {
                        "incomplete"
                    }
                );
            }
        }
    }
    Ok(())
}

/// CLI entry point: exits 2 on invalid arguments, 1 on operational failure, and 0 on success.
fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("oot-steam: {message}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("oot-steam: {message}");
            ExitCode::from(1)
        }
    }
}
