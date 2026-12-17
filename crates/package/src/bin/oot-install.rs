// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! `oot-install`: deterministic Linux and Windows application package builder,
//! verifier, and per-user install/update/rollback/uninstall CLI.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use oot_package::android::{
    install_android, rollback_android, stage_android_apk_bundle, status_android, uninstall_android,
    verify_android_apk_bundle, AndroidInstallOptions, AndroidPackageInputs,
    AndroidUninstallOptions,
};
use oot_package::macos::{
    install_macos, plan_ios_sideload_signing, rollback_macos, stage_macos_app_bundle, status_macos,
    uninstall_macos, verify_ios_ipa_file, verify_macos_app_bundle, write_ios_ipa_file, IosIpaInput,
    IosSideloadAction, IosSideloadPreflightInput, MacosInstallOptions, MacosPackageInputs,
    MacosUninstallOptions, MAX_IOS_MOBILEPROVISION_BYTES,
};
use oot_package::windows::{
    install_windows, rollback_windows, stage_windows_release_dir, status_windows,
    uninstall_windows, verify_windows_release, WindowsInstallPaths, WindowsPackageInput,
    WINDOWS_PNG_ICON_SIZES,
};
use oot_package::{
    verify_package_file, write_package_file, PackageInput, MAX_HELPER_BIN_BYTES, MAX_ICON_BYTES,
    MAX_LAUNCHER_BYTES,
};
use oot_platform_support::linux_install::LinuxInstallLayout;
#[cfg(windows)]
use oot_platform_support::windows_paths::WindowsAppLayout;
use oot_steam::AUTHORED_HICOLOR_ICONS;

/// CLI usage text printed on `--help` or argument errors.
const USAGE: &str = "\
usage:
  oot-install package --version VER --launcher FILE --output FILE [--launcher-ui-bin FILE] [--steam-bin FILE] [--install-bin FILE] [--icon SIZE=FILE]...
  oot-install verify --archive FILE
  oot-install install --archive FILE [--xdg-data-home DIR] [--home DIR]
  oot-install rollback [--xdg-data-home DIR] [--home DIR]
  oot-install uninstall [--xdg-data-home DIR] [--home DIR] [--steam-root DIR] [--steam-home DIR] [--user ID] [--allow-running] [--purge-builds]
  oot-install status [--xdg-data-home DIR] [--home DIR]
  oot-install package-windows --version VER --launcher FILE --output DIR [--launcher-ui-bin FILE] [--steam-bin FILE] [--install-bin FILE] [--ico FILE] [--icon SIZE=FILE]...
  oot-install verify-windows --release-dir DIR
  oot-install install-windows --release-dir DIR [--local-appdata DIR] [--appdata DIR]
  oot-install rollback-windows [--local-appdata DIR] [--appdata DIR]
  oot-install uninstall-windows [--local-appdata DIR] [--appdata DIR] [--purge-builds]
  oot-install status-windows [--local-appdata DIR] [--appdata DIR]
  oot-install package-macos --version VER --launcher FILE --output DIR [--bundle-id ID] [--min-macos VER] [--launcher-ui-bin FILE] [--install-bin FILE] [--icns FILE]
  oot-install verify-macos --bundle-dir DIR
  oot-install install-macos --bundle-dir DIR [--home DIR] [--sync-applications]
  oot-install rollback-macos [--home DIR]
  oot-install uninstall-macos [--home DIR] [--purge-builds]
  oot-install status-macos [--home DIR]
  oot-install package-android --version VER --launcher-lib FILE --output DIR [--application-id ID] [--version-code NUM] [--min-sdk NUM] [--target-sdk NUM] [--install-lib FILE]
  oot-install verify-android --bundle-dir DIR
  oot-install install-android --bundle-dir DIR [--files-dir DIR]
  oot-install rollback-android [--files-dir DIR]
  oot-install uninstall-android [--files-dir DIR] [--purge-builds]
  oot-install status-android [--files-dir DIR]
  oot-install package-ios --version VER --launcher FILE --output FILE [--bundle-id ID] [--min-ios VER] [--mobileprovision FILE] [--icon-iphone FILE] [--icon-ipad FILE]
  oot-install verify-ios --ipa FILE
  oot-install plan-ios-signing --bundle-id ID --team-id TEAM [--now UNIX_SECS] [--mobileprovision FILE] [--prior-log FILE]";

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
    /// Stage and strictly verify a deterministic Windows release directory.
    PackageWindows {
        /// Validated package version label.
        version: String,
        /// Path to `oot-universal.exe` binary input.
        launcher: PathBuf,
        /// Path to optional `oot-launcher-ui.exe` binary input.
        launcher_ui_bin: Option<PathBuf>,
        /// Output release directory path.
        output: PathBuf,
        /// Path to optional `oot-steam.exe` binary input.
        steam_bin: Option<PathBuf>,
        /// Path to optional `oot-install.exe` binary input.
        install_bin: Option<PathBuf>,
        /// Path to optional `icons/oot-universal.ico` input.
        ico: Option<PathBuf>,
        /// Custom `(size, png_path)` icon overrides.
        icons: Vec<(u32, PathBuf)>,
    },
    /// Strictly verify a staged Windows release directory against allowlist and manifest rules.
    VerifyWindows {
        /// Path to the Windows release directory to verify.
        release_dir: PathBuf,
    },
    /// Atomically install or upgrade a Windows release directory into `%LOCALAPPDATA%`.
    InstallWindows {
        /// Path to the Windows release directory to install.
        release_dir: PathBuf,
        /// Optional `%LOCALAPPDATA%` base directory override.
        local_appdata: Option<PathBuf>,
        /// Optional `%APPDATA%` base directory override.
        appdata: Option<PathBuf>,
    },
    /// Atomically roll a Windows installation back to the retained `previous` release slot.
    RollbackWindows {
        /// Optional `%LOCALAPPDATA%` base directory override.
        local_appdata: Option<PathBuf>,
        /// Optional `%APPDATA%` base directory override.
        appdata: Option<PathBuf>,
    },
    /// Remove installed Windows application files and optional build cache while preserving saves.
    UninstallWindows {
        /// Optional `%LOCALAPPDATA%` base directory override.
        local_appdata: Option<PathBuf>,
        /// Optional `%APPDATA%` base directory override.
        appdata: Option<PathBuf>,
        /// Also purge cached build artifacts while preserving user saves and settings.
        purge_builds: bool,
    },
    /// Print active/previous Windows installation versions and active verification state.
    StatusWindows {
        /// Optional `%LOCALAPPDATA%` base directory override.
        local_appdata: Option<PathBuf>,
        /// Optional `%APPDATA%` base directory override.
        appdata: Option<PathBuf>,
    },
    /// Stage and strictly verify a deterministic macOS `.app` bundle directory.
    PackageMacos {
        /// Validated package version label.
        version: String,
        /// Path to `Contents/MacOS/oot-universal` binary input.
        launcher: PathBuf,
        /// Optional `CFBundleIdentifier` override.
        bundle_id: Option<String>,
        /// Optional `LSMinimumSystemVersion` override.
        min_macos: Option<String>,
        /// Path to optional `Contents/MacOS/oot-launcher-ui` binary input.
        launcher_ui_bin: Option<PathBuf>,
        /// Path to optional `Contents/MacOS/oot-install` binary input.
        install_bin: Option<PathBuf>,
        /// Path to optional `Contents/Resources/AppIcon.icns` input.
        icns: Option<PathBuf>,
        /// Output `.app` bundle directory path.
        output: PathBuf,
    },
    /// Strictly verify a staged macOS `.app` bundle directory against allowlist and manifest rules.
    VerifyMacos {
        /// Path to the macOS `.app` bundle directory to verify.
        bundle_dir: PathBuf,
    },
    /// Atomically install or upgrade a macOS `.app` bundle into per-user Application Support.
    InstallMacos {
        /// Path to the macOS `.app` bundle directory to install.
        bundle_dir: PathBuf,
        /// Optional user home directory override.
        home: Option<PathBuf>,
        /// Also mirror the active bundle to `~/Applications/OOT-Universal.app`.
        sync_applications: bool,
    },
    /// Atomically roll a macOS installation back to the retained `previous` version.
    RollbackMacos {
        /// Optional user home directory override.
        home: Option<PathBuf>,
    },
    /// Remove installed macOS application files and optional build cache while preserving saves.
    UninstallMacos {
        /// Optional user home directory override.
        home: Option<PathBuf>,
        /// Also purge `<app_support_dir>/builds` while preserving user saves and settings.
        purge_builds: bool,
    },
    /// Print active/previous macOS installation versions and active verification state.
    StatusMacos {
        /// Optional user home directory override.
        home: Option<PathBuf>,
    },
    /// Stage and strictly verify a deterministic Android ARM64 APK/release directory.
    PackageAndroid {
        /// Validated application version label.
        version: String,
        /// Path to `lib/arm64-v8a/liboot_launcher.so` shared library input.
        launcher_lib: PathBuf,
        /// Optional Android `applicationId` override.
        application_id: Option<String>,
        /// Optional Android integer `versionCode` override.
        version_code: Option<u32>,
        /// Optional Android `minSdkVersion` override.
        min_sdk: Option<u32>,
        /// Optional Android `targetSdkVersion` override.
        target_sdk: Option<u32>,
        /// Path to optional `lib/arm64-v8a/liboot_install.so` shared library input.
        install_lib: Option<PathBuf>,
        /// Output staged APK bundle directory path.
        output: PathBuf,
    },
    /// Strictly verify a staged Android ARM64 APK bundle directory against allowlist and manifest rules.
    VerifyAndroid {
        /// Path to the staged Android bundle directory to verify.
        bundle_dir: PathBuf,
    },
    /// Atomically install or upgrade a staged Android bundle inside `<files_dir>`.
    InstallAndroid {
        /// Path to the staged Android bundle directory to install.
        bundle_dir: PathBuf,
        /// Optional app-private `<files_dir>` override (defaults to `ANDROID_FILES_DIR`).
        files_dir: Option<PathBuf>,
    },
    /// Atomically roll an Android sandbox installation back to the retained `previous` version.
    RollbackAndroid {
        /// Optional app-private `<files_dir>` override (defaults to `ANDROID_FILES_DIR`).
        files_dir: Option<PathBuf>,
    },
    /// Remove installed Android application files and optional synthetic build cache while preserving saves.
    UninstallAndroid {
        /// Optional app-private `<files_dir>` override (defaults to `ANDROID_FILES_DIR`).
        files_dir: Option<PathBuf>,
        /// Also purge `<files_dir>/oot-universal/synthetic-build` while preserving user saves and settings.
        purge_builds: bool,
    },
    /// Print active/previous Android installation versions and active verification state.
    StatusAndroid {
        /// Optional app-private `<files_dir>` override (defaults to `ANDROID_FILES_DIR`).
        files_dir: Option<PathBuf>,
    },
    /// Build and strictly verify a deterministic iOS `.ipa` archive.
    PackageIos {
        /// Validated application version label.
        version: String,
        /// Path to `OOT-Universal` iOS binary input.
        launcher: PathBuf,
        /// Optional `CFBundleIdentifier` override.
        bundle_id: Option<String>,
        /// Optional `MinimumOSVersion` override.
        min_ios: Option<String>,
        /// Optional `embedded.mobileprovision` input file.
        mobileprovision: Option<PathBuf>,
        /// Optional `AppIcon60x60@2x.png` input file.
        icon_iphone: Option<PathBuf>,
        /// Optional `AppIcon76x76@2x~ipad.png` input file.
        icon_ipad: Option<PathBuf>,
        /// Output `.ipa` file path.
        output: PathBuf,
    },
    /// Strictly verify a deterministic iOS `.ipa` archive.
    VerifyIos {
        /// Path to the `.ipa` file to verify.
        ipa: PathBuf,
    },
    /// Plan iOS 7-day `.mobileprovision` renewal and 3-step signing retry progression.
    PlanIosSigning {
        /// Reverse-DNS `CFBundleIdentifier`.
        bundle_id: String,
        /// Apple `DEVELOPMENT_TEAM` identifier.
        team_id: String,
        /// Optional current UTC Unix timestamp override (defaults to system clock).
        now_unix_secs: Option<i64>,
        /// Optional `.mobileprovision` file to inspect.
        mobileprovision: Option<PathBuf>,
        /// Optional prior signing failure log file to classify.
        prior_log: Option<PathBuf>,
    },
}

/// Consumes the next CLI argument for `flag`, returning a user-facing error if missing.
fn take_val(raw: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    raw.next().ok_or_else(|| format!("{flag} requires a value"))
}

/// Parses a `SIZE=FILE` `--icon` argument into `(size, path)`.
fn parse_icon_spec(spec: &str) -> Result<(u32, PathBuf), String> {
    let (size_s, path_s) = spec
        .split_once('=')
        .ok_or("--icon must be formatted as SIZE=FILE")?;
    let size: u32 = size_s
        .parse()
        .map_err(|_| format!("invalid icon size `{size_s}`"))?;
    Ok((size, PathBuf::from(path_s)))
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
                        icons.push(parse_icon_spec(&spec)?);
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
        "package-windows" => {
            let (mut version, mut launcher, mut output) = (None, None, None);
            let (mut launcher_ui_bin, mut steam_bin, mut install_bin, mut ico) =
                (None, None, None, None);
            let mut icons = Vec::new();
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--version" => version = Some(take_val(&mut raw, "--version")?),
                    "--launcher" | "--launcher-exe" => {
                        launcher = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    "--launcher-ui-bin" | "--launcher-ui-exe" => {
                        launcher_ui_bin = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    "--output" | "--output-dir" => {
                        output = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    "--steam-bin" | "--steam-exe" => {
                        steam_bin = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    "--install-bin" | "--install-exe" => {
                        install_bin = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    "--ico" => ico = Some(PathBuf::from(take_val(&mut raw, "--ico")?)),
                    "--icon" => {
                        let spec = take_val(&mut raw, "--icon")?;
                        icons.push(parse_icon_spec(&spec)?);
                    }
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::PackageWindows {
                version: version.ok_or("--version is required")?,
                launcher: launcher.ok_or("--launcher is required")?,
                launcher_ui_bin,
                output: output.ok_or("--output is required")?,
                steam_bin,
                install_bin,
                ico,
                icons,
            })
        }
        "verify-windows" => {
            let mut release_dir = None;
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--release-dir" | "--dir" => {
                        release_dir = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    other if !other.starts_with('-') && release_dir.is_none() => {
                        release_dir = Some(PathBuf::from(other))
                    }
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::VerifyWindows {
                release_dir: release_dir.ok_or("--release-dir is required")?,
            })
        }
        "install-windows" => {
            let (mut release_dir, mut local_appdata, mut appdata) = (None, None, None);
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--release-dir" | "--dir" => {
                        release_dir = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    "--local-appdata" => {
                        local_appdata = Some(PathBuf::from(take_val(&mut raw, "--local-appdata")?))
                    }
                    "--appdata" => appdata = Some(PathBuf::from(take_val(&mut raw, "--appdata")?)),
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::InstallWindows {
                release_dir: release_dir.ok_or("--release-dir is required")?,
                local_appdata,
                appdata,
            })
        }
        "rollback-windows" | "status-windows" => {
            let (mut local_appdata, mut appdata) = (None, None);
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--local-appdata" => {
                        local_appdata = Some(PathBuf::from(take_val(&mut raw, "--local-appdata")?))
                    }
                    "--appdata" => appdata = Some(PathBuf::from(take_val(&mut raw, "--appdata")?)),
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            if sub == "rollback-windows" {
                Ok(Command::RollbackWindows {
                    local_appdata,
                    appdata,
                })
            } else {
                Ok(Command::StatusWindows {
                    local_appdata,
                    appdata,
                })
            }
        }
        "uninstall-windows" => {
            let (mut local_appdata, mut appdata) = (None, None);
            let mut purge_builds = false;
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--local-appdata" => {
                        local_appdata = Some(PathBuf::from(take_val(&mut raw, "--local-appdata")?))
                    }
                    "--appdata" => appdata = Some(PathBuf::from(take_val(&mut raw, "--appdata")?)),
                    "--purge-builds" => purge_builds = true,
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::UninstallWindows {
                local_appdata,
                appdata,
                purge_builds,
            })
        }
        "package-macos" => {
            let (mut version, mut launcher, mut output) = (None, None, None);
            let (mut bundle_id, mut min_macos) = (None, None);
            let (mut launcher_ui_bin, mut install_bin, mut icns) = (None, None, None);
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--version" => version = Some(take_val(&mut raw, "--version")?),
                    "--launcher" => {
                        launcher = Some(PathBuf::from(take_val(&mut raw, "--launcher")?))
                    }
                    "--bundle-id" => bundle_id = Some(take_val(&mut raw, "--bundle-id")?),
                    "--min-macos" => min_macos = Some(take_val(&mut raw, "--min-macos")?),
                    "--launcher-ui-bin" => {
                        launcher_ui_bin =
                            Some(PathBuf::from(take_val(&mut raw, "--launcher-ui-bin")?))
                    }
                    "--install-bin" => {
                        install_bin = Some(PathBuf::from(take_val(&mut raw, "--install-bin")?))
                    }
                    "--icns" => icns = Some(PathBuf::from(take_val(&mut raw, "--icns")?)),
                    "--output" | "--output-dir" => {
                        output = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::PackageMacos {
                version: version.ok_or("--version is required")?,
                launcher: launcher.ok_or("--launcher is required")?,
                bundle_id,
                min_macos,
                launcher_ui_bin,
                install_bin,
                icns,
                output: output.ok_or("--output is required")?,
            })
        }
        "verify-macos" => {
            let mut bundle_dir = None;
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--bundle-dir" | "--dir" => {
                        bundle_dir = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    other if !other.starts_with('-') && bundle_dir.is_none() => {
                        bundle_dir = Some(PathBuf::from(other))
                    }
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::VerifyMacos {
                bundle_dir: bundle_dir.ok_or("--bundle-dir is required")?,
            })
        }
        "install-macos" => {
            let (mut bundle_dir, mut home) = (None, None);
            let mut sync_applications = false;
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--bundle-dir" | "--dir" => {
                        bundle_dir = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    "--home" => home = Some(PathBuf::from(take_val(&mut raw, "--home")?)),
                    "--sync-applications" => sync_applications = true,
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::InstallMacos {
                bundle_dir: bundle_dir.ok_or("--bundle-dir is required")?,
                home,
                sync_applications,
            })
        }
        "rollback-macos" | "status-macos" => {
            let mut home = None;
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--home" => home = Some(PathBuf::from(take_val(&mut raw, "--home")?)),
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            if sub == "rollback-macos" {
                Ok(Command::RollbackMacos { home })
            } else {
                Ok(Command::StatusMacos { home })
            }
        }
        "uninstall-macos" => {
            let mut home = None;
            let mut purge_builds = false;
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--home" => home = Some(PathBuf::from(take_val(&mut raw, "--home")?)),
                    "--purge-builds" => purge_builds = true,
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::UninstallMacos { home, purge_builds })
        }
        "package-android" => {
            let (mut version, mut launcher_lib, mut output) = (None, None, None);
            let (
                mut application_id,
                mut version_code,
                mut min_sdk,
                mut target_sdk,
                mut install_lib,
            ) = (None, None, None, None, None);
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--version" => version = Some(take_val(&mut raw, "--version")?),
                    "--launcher-lib" | "--launcher" => {
                        launcher_lib = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    "--application-id" | "--package-id" => {
                        application_id = Some(take_val(&mut raw, &flag)?)
                    }
                    "--version-code" => {
                        let raw_val = take_val(&mut raw, "--version-code")?;
                        version_code = Some(
                            raw_val
                                .parse()
                                .map_err(|_| format!("invalid --version-code `{raw_val}`"))?,
                        );
                    }
                    "--min-sdk" => {
                        let raw_val = take_val(&mut raw, "--min-sdk")?;
                        min_sdk = Some(
                            raw_val
                                .parse()
                                .map_err(|_| format!("invalid --min-sdk `{raw_val}`"))?,
                        );
                    }
                    "--target-sdk" => {
                        let raw_val = take_val(&mut raw, "--target-sdk")?;
                        target_sdk = Some(
                            raw_val
                                .parse()
                                .map_err(|_| format!("invalid --target-sdk `{raw_val}`"))?,
                        );
                    }
                    "--install-lib" | "--install-bin" => {
                        install_lib = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    "--output" | "--output-dir" => {
                        output = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::PackageAndroid {
                version: version.ok_or("--version is required")?,
                launcher_lib: launcher_lib.ok_or("--launcher-lib is required")?,
                application_id,
                version_code,
                min_sdk,
                target_sdk,
                install_lib,
                output: output.ok_or("--output is required")?,
            })
        }
        "verify-android" => {
            let mut bundle_dir = None;
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--bundle-dir" | "--dir" => {
                        bundle_dir = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    other if !other.starts_with('-') && bundle_dir.is_none() => {
                        bundle_dir = Some(PathBuf::from(other))
                    }
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::VerifyAndroid {
                bundle_dir: bundle_dir.ok_or("--bundle-dir is required")?,
            })
        }
        "install-android" => {
            let (mut bundle_dir, mut files_dir) = (None, None);
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--bundle-dir" | "--dir" => {
                        bundle_dir = Some(PathBuf::from(take_val(&mut raw, &flag)?))
                    }
                    "--files-dir" => {
                        files_dir = Some(PathBuf::from(take_val(&mut raw, "--files-dir")?))
                    }
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::InstallAndroid {
                bundle_dir: bundle_dir.ok_or("--bundle-dir is required")?,
                files_dir,
            })
        }
        "rollback-android" | "status-android" => {
            let mut files_dir = None;
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--files-dir" => {
                        files_dir = Some(PathBuf::from(take_val(&mut raw, "--files-dir")?))
                    }
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            if sub == "rollback-android" {
                Ok(Command::RollbackAndroid { files_dir })
            } else {
                Ok(Command::StatusAndroid { files_dir })
            }
        }
        "uninstall-android" => {
            let mut files_dir = None;
            let mut purge_builds = false;
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--files-dir" => {
                        files_dir = Some(PathBuf::from(take_val(&mut raw, "--files-dir")?))
                    }
                    "--purge-builds" => purge_builds = true,
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::UninstallAndroid {
                files_dir,
                purge_builds,
            })
        }
        "package-ios" => {
            let (mut version, mut launcher, mut output) = (None, None, None);
            let (mut bundle_id, mut min_ios, mut mobileprovision) = (None, None, None);
            let (mut icon_iphone, mut icon_ipad) = (None, None);
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--version" => version = Some(take_val(&mut raw, "--version")?),
                    "--launcher" => {
                        launcher = Some(PathBuf::from(take_val(&mut raw, "--launcher")?))
                    }
                    "--output" => output = Some(PathBuf::from(take_val(&mut raw, "--output")?)),
                    "--bundle-id" => bundle_id = Some(take_val(&mut raw, "--bundle-id")?),
                    "--min-ios" => min_ios = Some(take_val(&mut raw, "--min-ios")?),
                    "--mobileprovision" => {
                        mobileprovision =
                            Some(PathBuf::from(take_val(&mut raw, "--mobileprovision")?))
                    }
                    "--icon-iphone" => {
                        icon_iphone = Some(PathBuf::from(take_val(&mut raw, "--icon-iphone")?))
                    }
                    "--icon-ipad" => {
                        icon_ipad = Some(PathBuf::from(take_val(&mut raw, "--icon-ipad")?))
                    }
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::PackageIos {
                version: version.ok_or("--version is required")?,
                launcher: launcher.ok_or("--launcher is required")?,
                bundle_id,
                min_ios,
                mobileprovision,
                icon_iphone,
                icon_ipad,
                output: output.ok_or("--output is required")?,
            })
        }
        "verify-ios" => {
            let mut ipa = None;
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--ipa" => ipa = Some(PathBuf::from(take_val(&mut raw, "--ipa")?)),
                    other if !other.starts_with('-') && ipa.is_none() => {
                        ipa = Some(PathBuf::from(other))
                    }
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::VerifyIos {
                ipa: ipa.ok_or("--ipa is required")?,
            })
        }
        "plan-ios-signing" => {
            let (mut bundle_id, mut team_id) = (None, None);
            let (mut now_unix_secs, mut mobileprovision, mut prior_log) = (None, None, None);
            while let Some(flag) = raw.next() {
                match flag.as_str() {
                    "--bundle-id" => bundle_id = Some(take_val(&mut raw, "--bundle-id")?),
                    "--team-id" => team_id = Some(take_val(&mut raw, "--team-id")?),
                    "--now" => {
                        let val = take_val(&mut raw, "--now")?;
                        now_unix_secs =
                            Some(val.parse().map_err(|_| format!("bad --now `{val}`"))?);
                    }
                    "--mobileprovision" => {
                        mobileprovision =
                            Some(PathBuf::from(take_val(&mut raw, "--mobileprovision")?))
                    }
                    "--prior-log" => {
                        prior_log = Some(PathBuf::from(take_val(&mut raw, "--prior-log")?))
                    }
                    other => return Err(format!("unknown option `{other}`")),
                }
            }
            Ok(Command::PlanIosSigning {
                bundle_id: bundle_id.ok_or("--bundle-id is required")?,
                team_id: team_id.ok_or("--team-id is required")?,
                now_unix_secs,
                mobileprovision,
                prior_log,
            })
        }
        other => Err(format!("unknown subcommand `{other}`")),
    }
}

/// Checks whether `meta` represents a symlink or Win32 reparse point (`0x0400`).
fn is_input_link_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if oot_package::windows::is_win32_reparse_attribute(meta.file_attributes()) {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Reads a regular input file up to `limit` bytes, rejecting symlinks and oversized payloads.
fn read_input_file(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if is_input_link_or_reparse(&meta) || !meta.is_file() {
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

/// Resolves per-user Windows installation paths from `--local-appdata` and `--appdata` overrides,
/// falling back on Windows hosts to `WindowsAppLayout::resolve_from_env()` when omitted.
fn resolve_windows_paths(
    local_appdata: Option<&PathBuf>,
    appdata: Option<&PathBuf>,
) -> Result<WindowsInstallPaths, String> {
    match (local_appdata, appdata) {
        (Some(local), Some(roaming)) => {
            WindowsInstallPaths::from_roots(local, roaming).map_err(|e| e.to_string())
        }
        #[cfg(windows)]
        (None, None) => WindowsAppLayout::resolve_from_env()
            .map(|layout| WindowsInstallPaths::from_layout(&layout))
            .map_err(|e| e.to_string()),
        #[cfg(windows)]
        (Some(local), None) => {
            let env_roaming = std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .ok_or_else(|| "APPDATA is not set and --appdata was not provided".to_owned())?;
            WindowsInstallPaths::from_roots(local, &env_roaming).map_err(|e| e.to_string())
        }
        #[cfg(windows)]
        (None, Some(roaming)) => {
            let env_local = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .ok_or_else(|| {
                    "LOCALAPPDATA is not set and --local-appdata was not provided".to_owned()
                })?;
            WindowsInstallPaths::from_roots(&env_local, roaming).map_err(|e| e.to_string())
        }
        #[cfg(not(windows))]
        _ => Err("--local-appdata and --appdata are required on non-Windows hosts".to_owned()),
    }
}

/// Resolves the macOS home directory from `--home` or the `HOME` environment variable.
fn resolve_macos_home(home: Option<&PathBuf>) -> Result<PathBuf, String> {
    if let Some(dir) = home {
        return Ok(dir.clone());
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set and --home was not provided".to_owned())
}

/// Resolves the Android app-private `<files_dir>` from `--files-dir` or `ANDROID_FILES_DIR`.
fn resolve_android_files_dir(files_dir: Option<&PathBuf>) -> Result<PathBuf, String> {
    if let Some(dir) = files_dir {
        return Ok(dir.clone());
    }
    std::env::var_os("ANDROID_FILES_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| "ANDROID_FILES_DIR is not set and --files-dir was not provided".to_owned())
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
        Command::PackageWindows {
            version,
            launcher,
            launcher_ui_bin,
            output,
            steam_bin,
            install_bin,
            ico,
            icons,
        } => {
            let launcher_bytes = read_input_file(&launcher, MAX_LAUNCHER_BYTES)?;
            let mut input = WindowsPackageInput::new(version, launcher_bytes);
            if let Some(p) = launcher_ui_bin {
                input.launcher_ui_exe = Some(read_input_file(&p, MAX_LAUNCHER_BYTES)?);
            }
            if let Some(p) = steam_bin {
                input.steam_exe = Some(read_input_file(&p, MAX_HELPER_BIN_BYTES)?);
            }
            if let Some(p) = install_bin {
                input.install_exe = Some(read_input_file(&p, MAX_HELPER_BIN_BYTES)?);
            }
            if let Some(p) = ico {
                input.ico_bytes = Some(read_input_file(&p, MAX_ICON_BYTES)?);
            }
            if !icons.is_empty() {
                let mut custom = Vec::with_capacity(icons.len());
                for (size, p) in icons {
                    custom.push((size, read_input_file(&p, MAX_ICON_BYTES)?));
                }
                input.png_icons = custom;
            } else {
                input.png_icons = AUTHORED_HICOLOR_ICONS
                    .iter()
                    .filter(|(size, _)| WINDOWS_PNG_ICON_SIZES.contains(size))
                    .map(|(size, bytes)| (*size, bytes.to_vec()))
                    .collect();
            }
            let verified = stage_windows_release_dir(&input, &output).map_err(|e| e.to_string())?;
            println!("package_id: {}", verified.package_id);
            println!("app_version: {}", verified.app_version);
            println!("manifest_sha256: {}", verified.manifest_sha256);
            println!("files: {}", verified.members.len());
            println!("output: {}", output.display());
            Ok(())
        }
        Command::VerifyWindows { release_dir } => {
            let verified = verify_windows_release(&release_dir).map_err(|e| e.to_string())?;
            println!("package_id: {}", verified.package_id);
            println!("app_version: {}", verified.app_version);
            println!("manifest_sha256: {}", verified.manifest_sha256);
            println!("files: {}", verified.members.len());
            println!("verified: ok");
            Ok(())
        }
        Command::InstallWindows {
            release_dir,
            local_appdata,
            appdata,
        } => {
            let paths = resolve_windows_paths(local_appdata.as_ref(), appdata.as_ref())?;
            let outcome = install_windows(&paths, &release_dir).map_err(|e| e.to_string())?;
            println!("installed_version: {}", outcome.installed_version);
            if let Some(prev) = outcome.previous_version {
                println!("previous_version: {prev}");
            }
            println!("exec_path: {}", outcome.active_launcher_exe.display());
            if let Some(backup) = outcome.save_backup_root {
                println!("save_backup_root: {}", backup.display());
            }
            Ok(())
        }
        Command::RollbackWindows {
            local_appdata,
            appdata,
        } => {
            let paths = resolve_windows_paths(local_appdata.as_ref(), appdata.as_ref())?;
            let outcome = rollback_windows(&paths).map_err(|e| e.to_string())?;
            println!("active_version: {}", outcome.active_version);
            println!("rolled_back_from: {}", outcome.rolled_back_from);
            println!("exec_path: {}", outcome.active_launcher_exe.display());
            if let Some(backup) = outcome.save_backup_root {
                println!("save_backup_root: {}", backup.display());
            }
            Ok(())
        }
        Command::UninstallWindows {
            local_appdata,
            appdata,
            purge_builds,
        } => {
            let paths = resolve_windows_paths(local_appdata.as_ref(), appdata.as_ref())?;
            let outcome = uninstall_windows(&paths, purge_builds).map_err(|e| e.to_string())?;
            println!("removed_versions: {}", outcome.removed_versions.len());
            println!("removed_current_dir: {}", outcome.removed_current_dir);
            println!("removed_builds: {}", outcome.removed_builds.len());
            println!("saves_preserved: {}", outcome.saves_dir.display());
            println!("backups_preserved: {}", outcome.backups_dir.display());
            println!("settings_preserved: {}", outcome.settings_path.display());
            Ok(())
        }
        Command::StatusWindows {
            local_appdata,
            appdata,
        } => {
            let paths = resolve_windows_paths(local_appdata.as_ref(), appdata.as_ref())?;
            let status = status_windows(&paths).map_err(|e| e.to_string())?;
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
            println!("exec_path: {}", status.active_launcher_exe.display());
            println!("active_verified: {}", status.active_verified);
            Ok(())
        }
        Command::PackageMacos {
            version,
            launcher,
            bundle_id,
            min_macos,
            launcher_ui_bin,
            install_bin,
            icns,
            output,
        } => {
            let launcher_bytes = read_input_file(&launcher, MAX_LAUNCHER_BYTES)?;
            let mut input = MacosPackageInputs::new(version, launcher_bytes);
            if let Some(id) = bundle_id {
                input = input.with_bundle_identifier(id);
            }
            if let Some(ver) = min_macos {
                input = input.with_minimum_system_version(ver);
            }
            if let Some(p) = launcher_ui_bin {
                input = input.with_launcher_ui_bin(read_input_file(&p, MAX_LAUNCHER_BYTES)?);
            }
            if let Some(p) = install_bin {
                input = input.with_install_bin(read_input_file(&p, MAX_HELPER_BIN_BYTES)?);
            }
            if let Some(p) = icns {
                input = input.with_app_icon_icns(read_input_file(&p, MAX_ICON_BYTES)?);
            }
            let verified = stage_macos_app_bundle(&input, &output).map_err(|e| e.to_string())?;
            println!("package_id: {}", verified.package_id);
            println!("app_version: {}", verified.app_version);
            println!("manifest_sha256: {}", verified.manifest_sha256);
            println!("files: {}", verified.members.len());
            println!("output: {}", output.display());
            Ok(())
        }
        Command::VerifyMacos { bundle_dir } => {
            let verified = verify_macos_app_bundle(&bundle_dir).map_err(|e| e.to_string())?;
            println!("package_id: {}", verified.package_id);
            println!("app_version: {}", verified.app_version);
            println!("manifest_sha256: {}", verified.manifest_sha256);
            println!("files: {}", verified.members.len());
            println!("verified: ok");
            Ok(())
        }
        Command::InstallMacos {
            bundle_dir,
            home,
            sync_applications,
        } => {
            let home_dir = resolve_macos_home(home.as_ref())?;
            let opts =
                MacosInstallOptions::new(home_dir).with_sync_applications_bundle(sync_applications);
            let outcome = install_macos(&opts, &bundle_dir).map_err(|e| e.to_string())?;
            println!("installed_version: {}", outcome.installed_version);
            if let Some(prev) = outcome.previous_version {
                println!("previous_version: {prev}");
            }
            println!("active_bundle: {}", outcome.active_bundle.display());
            println!("exec_path: {}", outcome.active_launcher_bin.display());
            if let Some(backup) = outcome.save_backup_root {
                println!("save_backup_root: {}", backup.display());
            }
            Ok(())
        }
        Command::RollbackMacos { home } => {
            let home_dir = resolve_macos_home(home.as_ref())?;
            let outcome = rollback_macos(&home_dir).map_err(|e| e.to_string())?;
            println!("active_version: {}", outcome.active_version);
            println!("rolled_back_from: {}", outcome.rolled_back_from);
            println!("active_bundle: {}", outcome.active_bundle.display());
            println!("exec_path: {}", outcome.active_launcher_bin.display());
            if let Some(backup) = outcome.save_backup_root {
                println!("save_backup_root: {}", backup.display());
            }
            Ok(())
        }
        Command::UninstallMacos { home, purge_builds } => {
            let home_dir = resolve_macos_home(home.as_ref())?;
            let opts = MacosUninstallOptions::new(home_dir).with_purge_builds(purge_builds);
            let outcome = uninstall_macos(&opts).map_err(|e| e.to_string())?;
            println!("removed_versions: {}", outcome.removed_versions.len());
            println!("removed_current_dir: {}", outcome.removed_current_dir);
            println!("removed_builds: {}", outcome.removed_builds.len());
            println!("saves_preserved: {}", outcome.saves_dir.display());
            println!("backups_preserved: {}", outcome.save_backups_dir.display());
            println!("settings_preserved: {}", outcome.settings_file.display());
            Ok(())
        }
        Command::StatusMacos { home } => {
            let home_dir = resolve_macos_home(home.as_ref())?;
            let status = status_macos(&home_dir).map_err(|e| e.to_string())?;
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
            println!("active_bundle: {}", status.active_bundle.display());
            println!("exec_path: {}", status.active_launcher_bin.display());
            println!("active_verified: {}", status.active_verified);
            Ok(())
        }
        Command::PackageAndroid {
            version,
            launcher_lib,
            application_id,
            version_code,
            min_sdk,
            target_sdk,
            install_lib,
            output,
        } => {
            let launcher_bytes = read_input_file(&launcher_lib, MAX_LAUNCHER_BYTES)?;
            let mut input = AndroidPackageInputs::new(version, launcher_bytes);
            if let Some(id) = application_id {
                input = input.with_application_id(id);
            }
            if let Some(code) = version_code {
                input = input.with_version_code(code);
            }
            if let Some(sdk) = min_sdk {
                input = input.with_min_sdk(sdk);
            }
            if let Some(sdk) = target_sdk {
                input = input.with_target_sdk(sdk);
            }
            if let Some(p) = install_lib {
                input = input.with_install_lib(read_input_file(&p, MAX_HELPER_BIN_BYTES)?);
            }
            let verified = stage_android_apk_bundle(&input, &output).map_err(|e| e.to_string())?;
            println!("package_id: {}", verified.package_id);
            println!("app_version: {}", verified.app_version);
            println!("manifest_sha256: {}", verified.manifest_sha256);
            println!("files: {}", verified.members.len());
            println!("output: {}", output.display());
            Ok(())
        }
        Command::VerifyAndroid { bundle_dir } => {
            let verified = verify_android_apk_bundle(&bundle_dir).map_err(|e| e.to_string())?;
            println!("package_id: {}", verified.package_id);
            println!("app_version: {}", verified.app_version);
            println!("manifest_sha256: {}", verified.manifest_sha256);
            println!("files: {}", verified.members.len());
            println!("verified: ok");
            Ok(())
        }
        Command::InstallAndroid {
            bundle_dir,
            files_dir,
        } => {
            let files_root = resolve_android_files_dir(files_dir.as_ref())?;
            let opts = AndroidInstallOptions::new(files_root);
            let outcome = install_android(&opts, &bundle_dir).map_err(|e| e.to_string())?;
            println!("installed_version: {}", outcome.installed_version);
            if let Some(prev) = outcome.previous_version {
                println!("previous_version: {prev}");
            }
            println!("active_bundle: {}", outcome.active_bundle.display());
            println!("launcher_lib: {}", outcome.active_launcher_lib.display());
            if let Some(backup) = outcome.save_backup_root {
                println!("save_backup_root: {}", backup.display());
            }
            Ok(())
        }
        Command::RollbackAndroid { files_dir } => {
            let files_root = resolve_android_files_dir(files_dir.as_ref())?;
            let outcome = rollback_android(&files_root).map_err(|e| e.to_string())?;
            println!("active_version: {}", outcome.active_version);
            println!("rolled_back_from: {}", outcome.rolled_back_from);
            println!("active_bundle: {}", outcome.active_bundle.display());
            println!("launcher_lib: {}", outcome.active_launcher_lib.display());
            if let Some(backup) = outcome.save_backup_root {
                println!("save_backup_root: {}", backup.display());
            }
            Ok(())
        }
        Command::UninstallAndroid {
            files_dir,
            purge_builds,
        } => {
            let files_root = resolve_android_files_dir(files_dir.as_ref())?;
            let opts = AndroidUninstallOptions::new(files_root).with_purge_builds(purge_builds);
            let outcome = uninstall_android(&opts).map_err(|e| e.to_string())?;
            println!("removed_versions: {}", outcome.removed_versions.len());
            println!("removed_current_dir: {}", outcome.removed_current_dir);
            println!("removed_builds: {}", outcome.removed_builds.len());
            println!("saves_preserved: {}", outcome.saves_dir.display());
            println!("backups_preserved: {}", outcome.save_backups_dir.display());
            println!("settings_preserved: {}", outcome.settings_file.display());
            Ok(())
        }
        Command::StatusAndroid { files_dir } => {
            let files_root = resolve_android_files_dir(files_dir.as_ref())?;
            let status = status_android(&files_root).map_err(|e| e.to_string())?;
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
            println!("active_bundle: {}", status.active_bundle.display());
            println!("launcher_lib: {}", status.active_launcher_lib.display());
            println!("active_verified: {}", status.active_verified);
            Ok(())
        }
        Command::PackageIos {
            version,
            launcher,
            bundle_id,
            min_ios,
            mobileprovision,
            icon_iphone,
            icon_ipad,
            output,
        } => {
            let launcher_bytes = read_input_file(&launcher, MAX_LAUNCHER_BYTES)?;
            let mut input = IosIpaInput::new(version, launcher_bytes);
            if let Some(id) = bundle_id {
                input = input.with_bundle_identifier(id);
            }
            if let Some(ver) = min_ios {
                input = input.with_minimum_os_version(ver);
            }
            if let Some(p) = mobileprovision {
                input =
                    input.with_mobileprovision(read_input_file(&p, MAX_IOS_MOBILEPROVISION_BYTES)?);
            }
            if let Some(p) = icon_iphone {
                input = input.with_icon_iphone(read_input_file(&p, MAX_ICON_BYTES)?);
            }
            if let Some(p) = icon_ipad {
                input = input.with_icon_ipad(read_input_file(&p, MAX_ICON_BYTES)?);
            }
            let verified = write_ios_ipa_file(&input, &output).map_err(|e| e.to_string())?;
            println!("package_id: {}", verified.package_id);
            println!("app_version: {}", verified.app_version);
            println!("manifest_sha256: {}", verified.manifest_sha256);
            println!("files: {}", verified.members.len());
            println!("output: {}", output.display());
            Ok(())
        }
        Command::VerifyIos { ipa } => {
            let verified = verify_ios_ipa_file(&ipa).map_err(|e| e.to_string())?;
            println!("package_id: {}", verified.package_id);
            println!("app_version: {}", verified.app_version);
            println!("manifest_sha256: {}", verified.manifest_sha256);
            println!("files: {}", verified.members.len());
            println!("verified: ok");
            Ok(())
        }
        Command::PlanIosSigning {
            bundle_id,
            team_id,
            now_unix_secs,
            mobileprovision,
            prior_log,
        } => {
            let now = now_unix_secs.unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0)
            });
            let mut input = IosSideloadPreflightInput::new(bundle_id, team_id, now);
            if let Some(p) = mobileprovision {
                input = input.with_mobileprovision_bytes(read_input_file(
                    &p,
                    MAX_IOS_MOBILEPROVISION_BYTES,
                )?);
            }
            if let Some(p) = prior_log {
                let bytes = read_input_file(&p, 256 * 1024)?;
                let text = String::from_utf8_lossy(&bytes).into_owned();
                input = input.with_prior_failure(
                    oot_platform_support::apple_signing::SigningRetryStep::Step1PrimaryWithMemoryEntitlement,
                    text,
                );
            }
            let plan = plan_ios_sideload_signing(&input).map_err(|e| e.to_string())?;
            println!("needs_profile_renewal: {}", plan.needs_profile_renewal);
            println!("step1_bundle_id: {}", plan.retry_plan[0].bundle_identifier);
            println!("step2_bundle_id: {}", plan.retry_plan[1].bundle_identifier);
            println!("step3_bundle_id: {}", plan.retry_plan[2].bundle_identifier);
            let action = match &plan.recommended_action {
                IosSideloadAction::ReadyToInstall => "ready_to_install",
                IosSideloadAction::RenewProfileAndInstall => "renew_profile_and_install",
                IosSideloadAction::RetrySigning { .. } => "retry_signing",
                IosSideloadAction::AbortAndRollback { .. } => "abort_and_rollback",
            };
            println!("recommended_action: {action}");
            Ok(())
        }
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
