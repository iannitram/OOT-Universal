// SPDX-License-Identifier: MIT
//! Bench readiness on Linux and SteamOS: checks to pass before a boot test or
//! frame-rate run is meaningful.
//!
//! Adapted from `iannitram/universal-libs` `crates/linux/src/bench.rs`
//! (commit `ecf952f4e09f8b400c8d7f50244683b64847f005`, MIT).
//!
//! Every function accepts text or a directory path so the rules are testable
//! on any operating system: callers read [`PLATFORM_PROFILE_PATH`] and
//! [`LOADAVG_PATH`] themselves and pass the text in, and pass [`DRM_ROOT`] to
//! [`screen_awake`].

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::path::Path;

/// The firmware's platform profile (`low-power`, `balanced`, `performance`, ...).
/// Not every device exposes this file.
pub const PLATFORM_PROFILE_PATH: &str = "/sys/firmware/acpi/platform_profile";

/// The kernel's load averages file; the first field is the 1-minute load.
pub const LOADAVG_PATH: &str = "/proc/loadavg";

/// Directory where the kernel lists each GPU connector (`card0-eDP-1`, ...)
/// with its `status` and `dpms` files.
pub const DRM_ROOT: &str = "/sys/class/drm";

/// The platform profile a frame-rate run expects unless the caller names another.
pub const BENCH_PROFILE: &str = "performance";

/// Highest 1-minute load at which a run still counts as an idle machine.
pub const BENCH_MAX_LOAD1: f32 = 1.5;

/// Returns the trimmed profile name from the contents of [`PLATFORM_PROFILE_PATH`],
/// or `None` when the text is empty.
pub fn platform_profile(text: &str) -> Option<&str> {
    Some(text.trim()).filter(|p| !p.is_empty())
}

/// Parses the 1-minute load average from the contents of [`LOADAVG_PATH`].
///
/// Returns `None` when the first field is missing, unparseable, non-finite, or negative.
pub fn load1(loadavg_text: &str) -> Option<f32> {
    loadavg_text
        .split_whitespace()
        .next()?
        .parse::<f32>()
        .ok()
        .filter(|l| l.is_finite() && *l >= 0.0)
}

/// Checks bench readiness against [`BENCH_PROFILE`] and `max_load`.
pub fn bench_ready(profile: Option<&str>, load1: Option<f32>, max_load: f32) -> Result<(), String> {
    bench_ready_for(BENCH_PROFILE, profile, load1, max_load)
}

/// Checks whether a frame-rate run can start: the platform profile (when present)
/// equals `intended`, `max_load` is finite and non-negative, and the 1-minute load
/// is known and at most `max_load`.
///
/// Devices without a platform profile (`profile` is `None`) pass the profile check.
/// An unknown load or an invalid (`NaN`, infinite, or negative) `max_load` fails.
pub fn bench_ready_for(
    intended: &str,
    profile: Option<&str>,
    load1: Option<f32>,
    max_load: f32,
) -> Result<(), String> {
    let mut reasons = Vec::new();
    if let Some(p) = profile {
        if p != intended {
            reasons.push(format!(
                "the platform profile is {p}, not {intended}: set it before measuring"
            ));
        }
    }
    if !max_load.is_finite() || max_load < 0.0 {
        reasons.push(format!(
            "the maximum 1-minute load threshold ({max_load}) is invalid: must be finite and >= 0"
        ));
    } else {
        match load1 {
            None => reasons.push("the 1-minute load could not be read".to_string()),
            Some(l) if !l.is_finite() || l < 0.0 => {
                reasons.push("the 1-minute load could not be read".to_string())
            }
            Some(l) if l > max_load => reasons.push(format!(
                "the 1-minute load is {l:.2}, above {max_load:.2}: wait until nothing else runs \
                 (a build or another game)"
            )),
            Some(_) => {}
        }
    }
    if reasons.is_empty() {
        Ok(())
    } else {
        Err(reasons.join("; "))
    }
}

/// Returns the `powerprofilesctl` command that holds the `performance` power
/// profile while `game_pid` runs.
pub fn performance_hold_command(game_pid: u32, reason: &str) -> Vec<String> {
    [
        "powerprofilesctl",
        "launch",
        "-p",
        "performance",
        "-r",
        reason,
        "--",
        "tail",
        &format!("--pid={game_pid}"),
        "-f",
        "/dev/null",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect()
}

/// Checks whether a connected display under `drm_root` (pass [`DRM_ROOT`]) is awake.
///
/// Connectors whose `status` file is present and not `"connected"` are skipped.
/// Returns `Some(true)` if any connected display reports `dpms = On`,
/// `Some(false)` if every readable connected display is `Off`, `Standby`, or `Suspend`,
/// and `None` when none could be read.
pub fn screen_awake(drm_root: &Path) -> Option<bool> {
    let entries = std::fs::read_dir(drm_root).ok()?;
    let mut seen = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !(name.starts_with("card") && name.contains('-')) {
            continue;
        }
        let dir = entry.path();
        if let Ok(status) = std::fs::read_to_string(dir.join("status")) {
            if status.trim() != "connected" {
                continue;
            }
        }
        match std::fs::read_to_string(dir.join("dpms"))
            .as_deref()
            .map(str::trim)
        {
            Ok("On") => return Some(true),
            Ok("Off" | "Standby" | "Suspend") => seen = true,
            _ => {}
        }
    }
    seen.then_some(false)
}

/// Returns `true` when `XDG_SESSION_TYPE` resolves to `"wayland"` (case-insensitive).
pub fn is_wayland_session(var: &dyn Fn(&str) -> Option<String>) -> bool {
    var("XDG_SESSION_TYPE").is_some_and(|t| t.trim().eq_ignore_ascii_case("wayland"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn profile_is_the_trimmed_text() {
        assert_eq!(platform_profile("performance\n"), Some("performance"));
        assert_eq!(platform_profile("  low-power "), Some("low-power"));
        assert_eq!(platform_profile("\n"), None);
    }

    #[test]
    fn load1_is_the_first_field() {
        assert_eq!(load1("0.42 0.50 0.61 1/523 4242\n"), Some(0.42));
        assert_eq!(load1("21.07 9.10 4.00 30/900 77"), Some(21.07));
        assert_eq!(load1(""), None);
        assert_eq!(load1("busy 1 2"), None);
        assert_eq!(load1("NaN 1 2"), None);
        assert_eq!(load1("inf 1 2"), None);
        assert_eq!(load1("-1 1 2"), None);
    }

    #[test]
    fn ready_on_an_idle_machine_in_performance() {
        assert_eq!(
            bench_ready(Some("performance"), Some(0.3), BENCH_MAX_LOAD1),
            Ok(())
        );
        assert_eq!(bench_ready(None, Some(1.5), BENCH_MAX_LOAD1), Ok(()));
        assert_eq!(
            bench_ready_for("balanced", Some("balanced"), Some(0.1), 1.0),
            Ok(())
        );
    }

    #[test]
    fn not_ready_rejects_bad_profile_load_and_threshold() {
        let err = bench_ready(Some("low-power"), Some(0.2), BENCH_MAX_LOAD1).unwrap_err();
        assert!(err.contains("low-power, not performance"), "{err}");
        let err = bench_ready(Some("performance"), Some(21.0), BENCH_MAX_LOAD1).unwrap_err();
        assert!(err.contains("21.00, above 1.50"), "{err}");
        let err = bench_ready(Some("performance"), None, BENCH_MAX_LOAD1).unwrap_err();
        assert!(err.contains("could not be read"), "{err}");
        let err = bench_ready(Some("balanced"), Some(3.0), BENCH_MAX_LOAD1).unwrap_err();
        assert_eq!(err.matches("; ").count(), 1, "{err}");

        assert!(bench_ready(Some("performance"), Some(0.1), f32::NAN).is_err());
        assert!(bench_ready(Some("performance"), Some(0.1), -0.5).is_err());
        assert!(bench_ready(Some("performance"), Some(0.1), f32::INFINITY).is_err());
        assert!(bench_ready(Some("performance"), Some(f32::NAN), BENCH_MAX_LOAD1).is_err());
    }

    #[test]
    fn hold_command_tails_the_game() {
        assert_eq!(
            performance_hold_command(4242, "game running"),
            [
                "powerprofilesctl",
                "launch",
                "-p",
                "performance",
                "-r",
                "game running",
                "--",
                "tail",
                "--pid=4242",
                "-f",
                "/dev/null"
            ]
        );
    }

    fn drm(tag: &str, connectors: &[(&str, Option<&str>, Option<&str>)]) -> PathBuf {
        let base = std::fs::canonicalize(std::env::temp_dir()).expect("temp dir");
        let root = base.join(format!("oot-linux-drm-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("card0")).unwrap();
        std::fs::write(root.join("card0/dpms"), "On\n").unwrap();
        std::fs::create_dir_all(root.join("renderD128")).unwrap();
        for (name, status, dpms) in connectors {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            if let Some(s) = status {
                std::fs::write(dir.join("status"), format!("{s}\n")).unwrap();
            }
            if let Some(d) = dpms {
                std::fs::write(dir.join("dpms"), format!("{d}\n")).unwrap();
            }
        }
        root
    }

    #[test]
    fn screen_awake_reads_connected_connectors() {
        let root = drm(
            "on",
            &[
                ("card0-eDP-1", Some("connected"), Some("On")),
                ("card0-DP-1", Some("disconnected"), Some("Off")),
            ],
        );
        assert_eq!(screen_awake(&root), Some(true));
        std::fs::remove_dir_all(&root).unwrap();

        let root = drm(
            "off",
            &[
                ("card0-eDP-1", Some("connected"), Some("Off")),
                ("card0-DP-1", Some("disconnected"), Some("On")),
                ("card1-HDMI-A-1", None, Some("Standby")),
            ],
        );
        assert_eq!(screen_awake(&root), Some(false));
        std::fs::remove_dir_all(&root).unwrap();

        let root = drm("none", &[("card0-eDP-1", Some("connected"), None)]);
        assert_eq!(screen_awake(&root), None);
        std::fs::remove_dir_all(&root).unwrap();

        assert_eq!(screen_awake(&root.join("missing")), None);
    }

    #[test]
    fn wayland_by_session_type() {
        let var = |v: &'static str| move |k: &str| (k == "XDG_SESSION_TYPE").then(|| v.to_string());
        assert!(is_wayland_session(&var("wayland")));
        assert!(is_wayland_session(&var("Wayland\n")));
        assert!(!is_wayland_session(&var("x11")));
        assert!(!is_wayland_session(&|_: &str| None));
    }
}
