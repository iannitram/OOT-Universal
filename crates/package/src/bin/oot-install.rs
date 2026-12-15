// SPDX-License-Identifier: GPL-3.0-only
//! `oot-install`: deterministic Linux application package builder, verifier,
//! and per-user install/update/rollback/uninstall CLI.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use oot_package::{
    verify_package_file, write_package_file, PackageInput, MAX_HELPER_BIN_BYTES, MAX_ICON_BYTES,
    MAX_LAUNCHER_BYTES,
};
use oot_platform_support::linux_install::LinuxInstallLayout;
use oot_steam::AUTHORED_HICOLOR_ICONS;

/// CLI usage text printed on `--help` or argument errors.
const USAGE: &str = "\
usage:
  oot-install package --version VER --launcher FILE --output FILE [--launcher-ui-bin FILE] [--steam-bin FILE] [--install-bin FILE] [--icon SIZE=FILE]...
  oot-install verify --archive FILE
  oot-install install --archive FILE [--xdg-data-home DIR] [--home DIR]
  oot-install rollback [--xdg-data-home DIR] [--home DIR]
  oot-install uninstall [--xdg-data-home DIR] [--home DIR] [--steam-root DIR] [--steam-home DIR] [--user ID] [--allow-running] [--purge-builds]
  oot-install status [--xdg-data-home DIR] [--home DIR]";

/// Parsed `oot-install` subcommand and validated CLI arguments.
#[cfg_attr(not(unix), allow(dead_code))]
enum Command {
    /// Build and verify a deterministic USTAR application package archive.
    Package {
        /// Validated package version label.
        version: String,
        /// Path to `bin/oot-universal` binary input.
        launcher: PathBuf,
        /// Path to optional `bin/oot-launcher-ui` binary input.
        launcher_ui_bin: Option<PathBuf>,
        /// Output `.tar` file path.
        output: PathBuf,
        /// Path to optional `bin/oot-steam` binary input.
        steam_bin: Option<PathBuf>,
        /// Path to optional `bin/oot-install` binary input.
        install_bin: Option<PathBuf>,
        /// Custom `(size, png_path)` icon overrides.
        icons: Vec<(u32, PathBuf)>,
    },
    /// Verify a `.tar` package archive's USTAR structure, manifest, and SHA-256 digests.
    Verify {
        /// Path to the `.tar` archive to verify.
        archive: PathBuf,
    },
    /// Atomically install or upgrade an application release from a verified `.tar` archive.
    Install {
        /// Path to the `.tar` package archive to install.
        archive: PathBuf,
        /// Optional `XDG_DATA_HOME` directory override.
        xdg_data_home: Option<PathBuf>,
        /// Optional user home directory override.
        home: Option<PathBuf>,
    },
    /// Atomically roll `current` back to the retained `previous` release slot.
    Rollback {
        /// Optional `XDG_DATA_HOME` directory override.
        xdg_data_home: Option<PathBuf>,
        /// Optional user home directory override.
        home: Option<PathBuf>,
    },
    /// Remove installed application binaries, desktop entry, icons, and optional build cache.
    Uninstall {
        /// Optional `XDG_DATA_HOME` directory override.
        xdg_data_home: Option<PathBuf>,
        /// Optional user home directory override.
        home: Option<PathBuf>,
        /// Optional Steam installation root directory override.
        steam_root: Option<PathBuf>,
        /// Optional home directory override for Steam shortcut cleanup.
        steam_home: Option<PathBuf>,
        /// Optional Steam3 `accountid` target override.
        user: Option<u32>,
        /// Permit Steam shortcut removal even when Steam appears to be running.
        allow_running: bool,
        /// Also purge cached build artifacts while preserving user saves.
        purge_builds: bool,
    },
    /// Print current/previous installed release versions and path status.
    Status {
        /// Optional `XDG_DATA_HOME` directory override.
        xdg_data_home: Option<PathBuf>,
        /// Optional user home directory override.
        home: Option<PathBuf>,
    },
}

/// Consumes the next CLI argument for `flag`, returning a user-facing error if missing.
fn take_val(raw: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    raw.next().ok_or_else(|| format!("{flag} requires a value"))
}

/// Parses `oot-install` subcommand and flag arguments into a typed `Command`.
fn parse(mut raw: impl Iterator<Item = String>) -> Result<Command, String> {
    let sub = raw.next().ok_or("missing subcommand")?;
    match sub.as_str() {
        "package" => {
            let (mut version, mut launcher, mut output) = (None, None, None);
            let (mut launcher_ui_bin, mut steam_bin, mut install_bin) = (None, None, None);
            let mut icons = Vec::new();
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--version" => version = Some(take_val(&mut raw, "--version")?),
                    "--launcher" => {
                        launcher = Some(PathBuf::from(take_val(&mut raw, "--launcher")?))
                    }
                    "--launcher-ui-bin" => {
                        launcher_ui_bin =
                            Some(PathBuf::from(take_val(&mut raw, "--launcher-ui-bin")?))
                    }
                    "--output" => output = Some(PathBuf::from(take_val(&mut raw, "--output")?)),
                    "--steam-bin" => {
                        steam_bin = Some(PathBuf::from(take_val(&mut raw, "--steam-bin")?))
                    }
                    "--install-bin" => {
                        install_bin = Some(PathBuf::from(take_val(&mut raw, "--install-bin")?))
                    }
                    "--icon" => {
                        let spec = take_val(&mut raw, "--icon")?;
                        let (size_s, path_s) = spec
                            .split_once('=')
                            .ok_or("--icon must be formatted as SIZE=FILE")?;
                        let size: u32 = size_s
                            .parse()
                            .map_err(|_| format!("invalid icon size `{size_s}`"))?;
                        icons.push((size, PathBuf::from(path_s)));
                    }
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::Package {
                version: version.ok_or("--version is required")?,
                launcher: launcher.ok_or("--launcher is required")?,
                launcher_ui_bin,
                output: output.ok_or("--output is required")?,
                steam_bin,
                install_bin,
                icons,
            })
        }
        "verify" => {
            let mut archive = None;
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--archive" => archive = Some(PathBuf::from(take_val(&mut raw, "--archive")?)),
                    other if !other.starts_with('-') && archive.is_none() => {
                        archive = Some(PathBuf::from(other))
                    }
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::Verify {
                archive: archive.ok_or("--archive is required")?,
            })
        }
        "install" => {
            let (mut archive, mut xdg_data_home, mut home) = (None, None, None);
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--archive" => archive = Some(PathBuf::from(take_val(&mut raw, "--archive")?)),
                    "--xdg-data-home" => {
                        xdg_data_home = Some(PathBuf::from(take_val(&mut raw, "--xdg-data-home")?))
                    }
                    "--home" => home = Some(PathBuf::from(take_val(&mut raw, "--home")?)),
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::Install {
                archive: archive.ok_or("--archive is required")?,
                xdg_data_home,
                home,
            })
        }
        "rollback" | "status" => {
            let (mut xdg_data_home, mut home) = (None, None);
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--xdg-data-home" => {
                        xdg_data_home = Some(PathBuf::from(take_val(&mut raw, "--xdg-data-home")?))
                    }
                    "--home" => home = Some(PathBuf::from(take_val(&mut raw, "--home")?)),
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            if sub == "rollback" {
                Ok(Command::Rollback {
                    xdg_data_home,
                    home,
                })
            } else {
                Ok(Command::Status {
                    xdg_data_home,
                    home,
                })
            }
        }
        "uninstall" => {
            let (mut xdg_data_home, mut home) = (None, None);
            let (mut steam_root, mut steam_home, mut user) = (None, None, None);
            let mut allow_running = false;
            let mut purge_builds = false;
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--xdg-data-home" => {
                        xdg_data_home = Some(PathBuf::from(take_val(&mut raw, "--xdg-data-home")?))
                    }
                    "--home" => home = Some(PathBuf::from(take_val(&mut raw, "--home")?)),
                    "--steam-root" => {
                        steam_root = Some(PathBuf::from(take_val(&mut raw, "--steam-root")?))
                    }
                    "--steam-home" => {
                        steam_home = Some(PathBuf::from(take_val(&mut raw, "--steam-home")?))
                    }
                    "--user" => {
                        let id = take_val(&mut raw, "--user")?;
                        user = Some(id.parse().map_err(|_| format!("bad --user `{id}`"))?);
                    }
                    "--allow-running" => allow_running = true,
                    "--purge-builds" => purge_builds = true,
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::Uninstall {
                xdg_data_home,
                home,
                steam_root,
                steam_home,
                user,
                allow_running,
                purge_builds,
            })
        }
        other => Err(format!("unknown subcommand `{other}`")),
    }
}

/// Reads a regular input file up to `limit` bytes, rejecting symlinks and oversized payloads.
fn read_input_file(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("{} must be a regular file", path.display()));
    }
    if meta.len() > limit as u64 {
        return Err(format!("{} exceeds {limit} byte limit", path.display()));
    }
    let file = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    // Cap the read at `limit + 1` bytes so concurrent appends cannot cause unbounded allocation.
    let mut buf = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if buf.len() > limit {
        return Err(format!("{} exceeds {limit} byte limit", path.display()));
    }
    Ok(buf)
}

/// Resolves the per-user Linux install layout from CLI overrides or `XDG_DATA_HOME`/`HOME`.
#[cfg_attr(not(unix), allow(dead_code))]
fn resolve_layout(
    xdg_data_home: Option<&PathBuf>,
    home: Option<&PathBuf>,
) -> Result<LinuxInstallLayout, String> {
    let xdg_env = std::env::var_os("XDG_DATA_HOME");
    let home_env = std::env::var_os("HOME");
    let xdg_ref: Option<&OsStr> = xdg_data_home.map(|p| p.as_os_str()).or(xdg_env.as_deref());
    let home_ref: Option<&OsStr> = home.map(|p| p.as_os_str()).or(home_env.as_deref());
    LinuxInstallLayout::resolve(xdg_ref, home_ref).map_err(|e| e.to_string())
}

/// Executes the parsed `oot-install` subcommand and prints key-value summary output.
fn run(cmd: Command) -> Result<(), String> {
    match cmd {
        Command::Package {
            version,
            launcher,
            launcher_ui_bin,
            output,
            steam_bin,
            install_bin,
            icons,
        } => {
            let launcher_bytes = read_input_file(&launcher, MAX_LAUNCHER_BYTES)?;
            let mut input = PackageInput::new(version, launcher_bytes);
            if let Some(p) = launcher_ui_bin {
                input.launcher_ui_bin = Some(read_input_file(&p, MAX_LAUNCHER_BYTES)?);
            }
            if let Some(p) = steam_bin {
                input.steam_bin = Some(read_input_file(&p, MAX_HELPER_BIN_BYTES)?);
            }
            if let Some(p) = install_bin {
                input.install_bin = Some(read_input_file(&p, MAX_HELPER_BIN_BYTES)?);
            }
            if !icons.is_empty() {
                let mut custom = Vec::with_capacity(icons.len());
                for (size, p) in icons {
                    custom.push((size, read_input_file(&p, MAX_ICON_BYTES)?));
                }
                input.icons = custom;
            } else {
                input.icons = AUTHORED_HICOLOR_ICONS
                    .iter()
                    .map(|(size, bytes)| (*size, bytes.to_vec()))
                    .collect();
            }
            let verified = write_package_file(&input, &output).map_err(|e| e.to_string())?;
            println!("package_id: {}", verified.package_id);
            println!("app_version: {}", verified.app_version);
            println!("manifest_sha256: {}", verified.manifest_sha256);
            println!("files: {}", verified.members.len());
            println!("output: {}", output.display());
            Ok(())
        }
        Command::Verify { archive } => {
            let verified = verify_package_file(&archive).map_err(|e| e.to_string())?;
            println!("package_id: {}", verified.package_id);
            println!("app_version: {}", verified.app_version);
            println!("manifest_sha256: {}", verified.manifest_sha256);
            println!("files: {}", verified.members.len());
            println!("verified: ok");
            Ok(())
        }
        #[cfg(unix)]
        Command::Install {
            archive,
            xdg_data_home,
            home,
        } => {
            let layout = resolve_layout(xdg_data_home.as_ref(), home.as_ref())?;
            let outcome = oot_package::install::install_package_file(&layout, &archive)
                .map_err(|e| e.to_string())?;
            println!("installed_version: {}", outcome.installed_version);
            if let Some(prev) = outcome.previous_version {
                println!("previous_version: {prev}");
            }
            println!("exec_path: {}", outcome.exec_path);
            println!("desktop_file: {}", layout.desktop_file().display());
            Ok(())
        }
        #[cfg(unix)]
        Command::Rollback {
            xdg_data_home,
            home,
        } => {
            let layout = resolve_layout(xdg_data_home.as_ref(), home.as_ref())?;
            let outcome =
                oot_package::install::rollback_version(&layout).map_err(|e| e.to_string())?;
            println!("active_version: {}", outcome.active_version);
            println!("rolled_back_from: {}", outcome.rolled_back_from);
            println!("exec_path: {}", outcome.exec_path);
            Ok(())
        }
        #[cfg(unix)]
        Command::Uninstall {
            xdg_data_home,
            home,
            steam_root,
            steam_home,
            user,
            allow_running,
            purge_builds,
        } => {
            let layout = resolve_layout(xdg_data_home.as_ref(), home.as_ref())?;
            // Propagate CLI `--home` and ambient `XDG_CONFIG_HOME` directly into
            // `UninstallOptions` so overlap checks and reported preserved paths use the exact
            // same home directory without mismatching `$HOME`.
            let options = oot_package::uninstall::UninstallOptions {
                purge_builds,
                xdg_config_home: std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
                home: home.clone(),
            };
            let outcome = if let Some(steam_root) = steam_root {
                let probe_home = steam_home
                    .or(home)
                    .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
                    .ok_or(
                        "--steam-home or --home is required with --steam-root when HOME is unset",
                    )?;
                let probe = oot_steam::FsSteamProbe::for_home(probe_home);
                let opts = oot_package::uninstall::SteamUninstallOptions {
                    steam_root,
                    user,
                    allow_running,
                };
                oot_package::uninstall::uninstall_with_options(
                    &layout,
                    Some((&opts, &probe)),
                    &options,
                )
                .map_err(|e| e.to_string())?
            } else {
                oot_package::uninstall::uninstall_with_options(&layout, None, &options)
                    .map_err(|e| e.to_string())?
            };
            println!("removed_versions: {}", outcome.removed_versions.len());
            println!("removed_current_link: {}", outcome.removed_current_link);
            println!(
                "removed_desktop_files: {}",
                outcome.removed_desktop_files.len()
            );
            println!("removed_builds: {}", outcome.removed_builds.len());
            println!("saves_preserved: {}", outcome.saves_dir.display());
            println!("backups_preserved: {}", outcome.backups_dir.display());
            if let Some(settings) = outcome.settings_path {
                println!("settings_preserved: {}", settings.display());
            }
            Ok(())
        }
        #[cfg(unix)]
        Command::Status {
            xdg_data_home,
            home,
        } => {
            let layout = resolve_layout(xdg_data_home.as_ref(), home.as_ref())?;
            let status =
                oot_package::install::read_install_status(&layout).map_err(|e| e.to_string())?;
            println!(
                "active_version: {}",
                status.active_version.as_deref().unwrap_or("none")
            );
            println!(
                "previous_version: {}",
                status.previous_version.as_deref().unwrap_or("none")
            );
            println!(
                "installed_versions: {}",
                status.installed_versions.join(",")
            );
            println!("exec_path: {}", status.exec_path);
            println!("desktop_entry_present: {}", status.desktop_entry_present);
            Ok(())
        }
        #[cfg(not(unix))]
        Command::Install { .. }
        | Command::Rollback { .. }
        | Command::Uninstall { .. }
        | Command::Status { .. } => Err(
            "per-user Linux install/rollback/uninstall is only supported on Unix hosts".to_owned(),
        ),
    }
}

/// CLI entry point: exits 2 on invalid arguments, 1 on runtime failure, and 0 on success.
fn main() -> ExitCode {
    let cmd = match parse(std::env::args().skip(1)) {
        Ok(cmd) => cmd,
        Err(msg) => {
            eprintln!("oot-install: {msg}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(cmd) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("oot-install: {msg}");
            ExitCode::FAILURE
        }
    }
}
