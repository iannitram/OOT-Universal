//! How [`RuntimeLaunchConfig`] reaches the pinned ProjectReLink runtime.
//!
//! The runtime's argv is `[image.bin] [--romfs <dir>] [--user <dir>] [--trace]
//! [--prepare-shaders]`; any other token is taken as the image path. Settings
//! therefore travel as `relink_options.ini` keys, `relink_env.txt` lines and
//! process environment, and argv carries only the image, the RomFS folder and
//! the save folder. `--romfs` must be explicit: the runtime defaults it to
//! `<exe dir>/romfs` only when no image is given, and OoT's `MountRom` is fatal
//! without it (`host/nn_fs.c`).
//!
//! Mapping (provisional, owner to confirm: R10 settings mapping, R11 update
//! check, U13 upscaling & frame pacing):
//! - Native resolution: render scale `resolution=1` (100%). Explicit sizes also
//!   set `HOS_WINDOW_SIZE=<w>x<h>` (the runtime ignores sizes under 64; sizes over 16384 are not emitted).
//! - Inherited `HOS_ENV_FILE` (and `HOS_WINDOW_SIZE` when unwanted) are listed in
//!   `env_remove` so the spawner clears them; `relink_env.txt` stays authoritative.
//! - Upscaler off: `upscaling=0`; platform default: `upscaling=1` (Catmull-Rom);
//!   high: `upscaling=2`.
//! - U13 FSR-Vulkan (`UpscalerMode::FsrVulkan` when upscaler != `Off`): sets
//!   `RX_VK_UPSCALE=fsr1`, `RX_VK_FSR_QUALITY`, and `RX_VK_FSR_SHARPNESS`, while
//!   removing MetalFX env vars.
//! - U13 MetalFX (`MetalFxSpatial` / `MetalFxTemporal` when upscaler != `Off`): sets
//!   `OOT_METALFX_MODE=spatial|temporal`, `OOT_METALFX_QUALITY`, and
//!   `OOT_METALFX_SHARPNESS`, while removing `RX_VK_UPSCALE` and FSR-Vulkan vars.
//! - When upscaler is `Off` or mode is `Auto`, all native upscaler env vars
//!   (`RX_VK_UPSCALE`, `RX_VK_FSR_*`, `OOT_METALFX_*`) are removed from both
//!   `relink_env.txt` and the process environment (`env_remove`) so stale lines
//!   never override `relink_options.ini`.
//! - Frame pacing: `RX_VK_FRAME_PACING=low_latency|smooth` when explicitly set,
//!   or removed when `FramePacingMode::Auto`.
//! - 60 FPS: `HOS_FPS_CAP=0`, 30 FPS: `HOS_FPS_CAP=30`; `HOS_FPS_UNLOCKED=0`.
//! - Extras off forces `frame_generation=0` and drops `RX_VK_FRAMEGEN_MULT`;
//!   extras on leaves both alone. `HOS_DYNRES` is always dropped so it never
//!   overrides `relink_options.ini`.
//! - Renderer diagnostics (`RX_VK_WAIT_GPU`, `RX_VK_FAST_SYNC`, `RX_VK_FRAME_LOG`)
//!   are hidden and off: [`RuntimeInvocation::new`] never touches them, and no
//!   [`RuntimeLaunchConfig`] or settings field reaches them. Only
//!   [`RuntimeInvocation::with_renderer_diagnostics`] writes them, for matched
//!   captures of #159. Diagnostic only, not a fix.
//! - `RELINK_NO_UPDATE_CHECK=1` keeps the base's own update offer off. With an
//!   image on argv the runtime skips its update check anyway; this is a guard.
//!
//! ## Remaining / Implementation Guide (`U07`, `U13`, `M12`, `M13`, `M16`, `M17`, `M18`)
//! - **Implemented today:** Deterministic translation of `RuntimeLaunchConfig` into pinned
//!   ProjectReLink `relink_options.ini` (`upscaling=0|1|2`, `resolution`, `frame_generation`),
//!   `relink_env.txt` (including U13 FSR-Vulkan, MetalFX, and frame-pacing env bindings),
//!   argv, and scrubbed env.
//! - **Missing:**
//!   1. **Apple Metal (`U07`, `M12`, `M16`, `M17`) & Android (`M18`) invocation contract:**
//!      Add renderer-backend selection and shader/Metal cache path wiring for non-Vulkan
//!      Apple hosts and mobile in-process runtime entrypoints (where argv/env files are
//!      passed structurally rather than spawned via CLI).
//! - **Invariants to preserve:** `RELINK_NO_UPDATE_CHECK=1` always set, `HOS_ENV_FILE`
//!   always scrubbed, `frame_generation=0` when `base_extras` is `false`, stale U13 upscaler
//!   env vars scrubbed whenever inactive, and `M10` path bounds/traversal checks.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::launch_config::{LaunchFrameCap, LaunchResolution, LaunchUpscaler};
use crate::options_ini::{apply_file, apply_file_exact, IniEdit};
use crate::RuntimeLaunchConfig;

/// Image name the runtime opens, relative to its working folder.
pub const IMAGE_NAME: &str = "image.bin";
/// CLI flag enabling shader cache warmup without launching a gameplay session.
pub const PREPARE_SHADERS_FLAG: &str = "--prepare-shaders";
/// Maximum byte length accepted for runtime executable and save directory paths.
pub const MAX_INVOCATION_PATH_BYTES: usize = 4096;
/// RomFS folder beside the executable.
const ROMFS_DIR: &str = "romfs";
const OPTIONS_INI: &str = "relink_options.ini";
const ENV_FILE: &str = "relink_env.txt";
/// Smallest window side the runtime accepts (`host/display.c`).
const MIN_WINDOW_SIDE: u32 = 64;
/// Largest window side emitted. The runtime parses the size with `sscanf("%dx%d")`,
/// so anything near `INT_MAX` is undefined behaviour; 16384 is the common GPU
/// texture limit and far above any real display.
const MAX_WINDOW_SIDE: u32 = 16384;
/// Variables an inherited environment must not be allowed to set: the runtime
/// reads `HOS_ENV_FILE` instead of `relink_env.txt` when it is present.
const ALWAYS_REMOVED_ENV: &str = "HOS_ENV_FILE";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvocationError {
    /// The executable path is relative or has no parent folder or file name.
    RelativeExecutable,
    /// The save folder path is relative.
    RelativeUserDir,
    /// A path exceeds bounds or contains traversal or control characters.
    InvalidPath,
    /// The frame log path is relative, not valid UTF-8 or contains a line break.
    InvalidFrameLogPath,
}

impl fmt::Display for InvocationError {
    // Formats a plain-language validation error for invalid launch paths.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RelativeExecutable => f.write_str("runtime executable path must be absolute"),
            Self::RelativeUserDir => f.write_str("save folder path must be absolute"),
            Self::InvalidPath => {
                f.write_str("path exceeds bounds or contains forbidden traversal or control bytes")
            }
            Self::InvalidFrameLogPath => {
                f.write_str("frame log path must be absolute, valid UTF-8 and free of line breaks")
            }
        }
    }
}

impl std::error::Error for InvocationError {}

/// Hidden diagnostic switches for the Vulkan renderer. Not a setting: nothing
/// in the launcher exposes it, and the default writes nothing.
///
/// `None` means the switch is cleared (its line is removed and it is dropped
/// from the process environment); `Some` writes it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RendererDiagnostics {
    /// `RX_VK_WAIT_GPU=<0|1>`.
    pub wait_gpu: Option<bool>,
    /// `RX_VK_FAST_SYNC=<0|1>`.
    pub fast_sync: Option<bool>,
    /// `RX_VK_FRAME_LOG=<absolute file>`: where the renderer writes its frame CSV.
    pub frame_log: Option<PathBuf>,
}

/// Everything needed to start the pinned runtime with the player's settings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeInvocation {
    pub executable: PathBuf,
    /// The game folder, as the runtime resolves it (`hos_game_path_a`): the
    /// executable's folder, or the folder above when the executable sits in a
    /// `bin` folder and `image.bin` exists in that parent (the packaged
    /// layout). The runtime finds its image and both files here.
    pub cwd: PathBuf,
    /// `image.bin --romfs <folder>/romfs --user <save folder>` and nothing else.
    pub args: Vec<OsString>,
    /// Environment to set on the process, sorted by name.
    pub env: Vec<(String, String)>,
    /// Variables to remove from the inherited environment before spawning,
    /// sorted by name. Never overlaps `env`.
    pub env_remove: Vec<String>,
    pub options_ini_path: PathBuf,
    pub options_ini_edits: Vec<IniEdit>,
    pub env_file_path: PathBuf,
    pub env_file_edits: Vec<IniEdit>,
}

impl RuntimeInvocation {
    /// Builds the invocation for `executable` with `user_dir` as the save folder.
    pub fn new(
        config: &RuntimeLaunchConfig,
        executable: &Path,
        user_dir: &Path,
    ) -> Result<Self, InvocationError> {
        Self::build(config, executable, user_dir, false)
    }

    /// Builds an invocation for shader cache pre-warming (`--prepare-shaders`)
    /// without starting a gameplay session.
    pub fn prepare_shaders(executable: &Path, user_dir: &Path) -> Result<Self, InvocationError> {
        Self::build(&RuntimeLaunchConfig::default(), executable, user_dir, true)
    }

    /// Constructs a validated [`RuntimeInvocation`] with or without `--prepare-shaders`.
    fn build(
        config: &RuntimeLaunchConfig,
        executable: &Path,
        user_dir: &Path,
        prepare_shaders: bool,
    ) -> Result<Self, InvocationError> {
        validate_bounded_abs_path(executable, true, InvocationError::RelativeExecutable)?;
        let resolved = runtime_view_of(executable);
        let cwd = match resolved.parent() {
            Some(parent) => game_folder(parent),
            None => return Err(InvocationError::RelativeExecutable),
        };
        validate_bounded_abs_path(user_dir, false, InvocationError::RelativeUserDir)?;

        let mut options = vec![IniEdit::set(
            "resolution",
            "1", // native render scale; explicit sizes change the window instead
        )];
        options.push(IniEdit::set(
            "upscaling",
            match config.upscaler() {
                LaunchUpscaler::Off => "0",
                LaunchUpscaler::PlatformDefault => "1",
                LaunchUpscaler::High => "2",
            },
        ));
        if !config.base_extras() {
            options.push(IniEdit::set("frame_generation", "0"));
        }

        let mut env_file = vec![
            IniEdit::set(
                "HOS_FPS_CAP",
                &match config.frame_cap() {
                    LaunchFrameCap::Fps60 => 0,
                    LaunchFrameCap::Fps30 => 30,
                }
                .to_string(),
            ),
            IniEdit::set("HOS_FPS_UNLOCKED", "0"),
            IniEdit::set("RELINK_NO_UPDATE_CHECK", "1"),
        ];
        // Emit HOS_WINDOW_SIZE only within runtime-safe bounds; otherwise clear any stale value.
        match config.resolution() {
            LaunchResolution::Explicit { width, height }
                if (MIN_WINDOW_SIDE..=MAX_WINDOW_SIDE).contains(&width.get())
                    && (MIN_WINDOW_SIDE..=MAX_WINDOW_SIDE).contains(&height.get()) =>
            {
                env_file.push(IniEdit::set(
                    "HOS_WINDOW_SIZE",
                    &format!("{}x{}", width.get(), height.get()),
                ));
            }
            _ => env_file.push(IniEdit::remove("HOS_WINDOW_SIZE")),
        }
        // The runtime applies HOS_DYNRES after the ini, so a stale one would win.
        env_file.push(IniEdit::remove("HOS_DYNRES"));

        // Propagate U13 FSR-Vulkan / MetalFX and frame-pacing env vars, scrubbing all inactive keys.
        let (upscaling_set, upscaling_remove) = config.upscaling_env_bindings();
        for (key, value) in upscaling_set {
            env_file.push(IniEdit::set(key, &value));
        }
        for key in upscaling_remove {
            env_file.push(IniEdit::remove(key));
        }

        if !config.base_extras() {
            env_file.push(IniEdit::remove("RX_VK_FRAMEGEN_MULT"));
        }
        env_file.sort_by(|a, b| a.key.cmp(&b.key));

        let mut env: Vec<(String, String)> = env_file
            .iter()
            .filter_map(|e| e.value.clone().map(|v| (e.key.clone(), v)))
            .collect();
        env.sort();
        let mut env_remove: Vec<String> = env_file
            .iter()
            .filter(|e| e.value.is_none())
            .map(|e| e.key.clone())
            .collect();
        env_remove.push(ALWAYS_REMOVED_ENV.to_owned());
        env_remove.sort();

        let romfs = cwd.join(ROMFS_DIR);
        let mut args = vec![
            OsString::from(IMAGE_NAME),
            OsString::from("--romfs"),
            romfs.into_os_string(),
            OsString::from("--user"),
            user_dir.as_os_str().to_owned(),
        ];
        if prepare_shaders {
            args.push(OsString::from(PREPARE_SHADERS_FLAG));
        }

        Ok(Self {
            executable: executable.to_path_buf(),
            options_ini_path: cwd.join(OPTIONS_INI),
            env_file_path: cwd.join(ENV_FILE),
            cwd,
            args,
            env,
            env_remove,
            options_ini_edits: options,
            env_file_edits: env_file,
        })
    }

    /// Applies hidden renderer diagnostics. All three switches become managed:
    /// each one is written when `Some` and removed when `None`, so a stale line
    /// from an earlier capture cannot linger. Without this call none of them is
    /// touched. The diagnostic lines are written to `relink_env.txt` and set
    /// in the process environment, like the other runtime variables.
    pub fn with_renderer_diagnostics(
        mut self,
        diagnostics: &RendererDiagnostics,
    ) -> Result<Self, InvocationError> {
        // Reject relative, non-UTF-8, or multiline paths before writing to relink_env.txt.
        let frame_log = match &diagnostics.frame_log {
            None => None,
            Some(path) => {
                let text = path.to_str().ok_or(InvocationError::InvalidFrameLogPath)?;
                if !path.is_absolute() || text.contains(['\n', '\r']) {
                    return Err(InvocationError::InvalidFrameLogPath);
                }
                Some(text.to_owned())
            }
        };
        let flag = |on: bool| if on { "1" } else { "0" }.to_owned();
        let switches = [
            ("RX_VK_FAST_SYNC", diagnostics.fast_sync.map(flag)),
            ("RX_VK_FRAME_LOG", frame_log),
            ("RX_VK_WAIT_GPU", diagnostics.wait_gpu.map(flag)),
        ];
        for (key, value) in switches {
            self.env_file_edits.retain(|e| e.key != key);
            self.env.retain(|(k, _)| k != key);
            self.env_remove.retain(|k| k != key);
            match value {
                Some(value) => {
                    self.env_file_edits.push(IniEdit::set(key, &value));
                    self.env.push((key.to_owned(), value));
                }
                None => {
                    self.env_file_edits.push(IniEdit::remove(key));
                    self.env_remove.push(key.to_owned());
                }
            }
        }
        self.env_file_edits.sort_by(|a, b| a.key.cmp(&b.key));
        self.env.sort();
        self.env_remove.sort();
        Ok(self)
    }

    /// Merges the settings into `relink_options.ini` and `relink_env.txt`
    /// beside the executable, each replaced atomically. Run before starting
    /// the process; the runtime reads both at startup.
    pub fn write_files(&self) -> io::Result<()> {
        apply_file_exact(&self.options_ini_path, &self.options_ini_edits)?;
        apply_file(&self.env_file_target(), &self.env_file_edits)?;
        Ok(())
    }

    /// The file the runtime will read for the environment lines: it tries
    /// `relink_env.txt` and falls back to `relink_env.txt.txt` (an editor that
    /// hides extensions) only when the first is missing.
    fn env_file_target(&self) -> PathBuf {
        if self.env_file_path.exists() {
            return self.env_file_path.clone();
        }
        let mut fallback = self.env_file_path.clone().into_os_string();
        fallback.push(".txt");
        let fallback = PathBuf::from(fallback);
        if fallback.is_file() {
            fallback
        } else {
            self.env_file_path.clone()
        }
    }
}

/// The path the runtime sees for itself. On Linux it comes from
/// `readlink /proc/self/exe`, which has every symlink resolved; a path that
/// cannot be resolved (not there yet) is used as given. Other hosts report the
/// path they were started with.
#[cfg(target_os = "linux")]
fn runtime_view_of(executable: &Path) -> PathBuf {
    std::fs::canonicalize(executable).unwrap_or_else(|_| executable.to_path_buf())
}

/// Returns the executable path without symlink resolution on non-Linux hosts,
/// matching what those platforms report to the runtime.
#[cfg(not(target_os = "linux"))]
fn runtime_view_of(executable: &Path) -> PathBuf {
    executable.to_path_buf()
}

/// Mirrors `hos_game_path_a`: an executable in a folder named `bin` whose
/// parent holds `image.bin` belongs to the parent's game folder.
fn game_folder(exe_dir: &Path) -> PathBuf {
    let is_bin = exe_dir.file_name().is_some_and(|n| {
        if cfg!(windows) {
            n.to_string_lossy().eq_ignore_ascii_case("bin")
        } else {
            n == "bin"
        }
    });
    match exe_dir.parent() {
        Some(parent) if is_bin && parent.join(IMAGE_NAME).exists() => parent.to_path_buf(),
        _ => exe_dir.to_path_buf(),
    }
}

/// Verifies `path` is absolute, bounded to [`MAX_INVOCATION_PATH_BYTES`], and free of `..` or control bytes.
fn validate_bounded_abs_path(
    path: &Path,
    require_file_name: bool,
    relative_err: InvocationError,
) -> Result<(), InvocationError> {
    if !path.is_absolute() || (require_file_name && path.file_name().is_none()) {
        return Err(relative_err);
    }
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.len() > MAX_INVOCATION_PATH_BYTES
        || bytes.contains(&0)
        || bytes.contains(&b'\n')
        || bytes.contains(&b'\r')
    {
        return Err(InvocationError::InvalidPath);
    }
    if path.components().any(|c| {
        matches!(c, Component::ParentDir) || matches!(c, Component::Normal(s) if s == "..")
    }) {
        return Err(InvocationError::InvalidPath);
    }
    Ok(())
}
