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
//! ## Remaining / Implementation Guide (`U07`, `U13`, `M12`, `M13`, `M16`, `M18`)
//! - **Implemented today:** Deterministic translation of `RuntimeLaunchConfig` into pinned
//!   ProjectReLink `relink_options.ini` (`upscaling=0|1|2`, `resolution`, `frame_generation`),
//!   `relink_env.txt` (including U13 FSR-Vulkan, MetalFX, and frame-pacing env bindings),
//!   argv, and scrubbed env.
//! - **Missing:**
//!   1. **macOS Apple Metal (`U07`, `M12`, `M16`) & Android (`M18`) invocation contract:**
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
use crate::{RuntimeLaunchConfig, StereoMode};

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
/// Environment variable selecting the Apple Metal renderer backend (`U07`).
pub const ENV_METAL_BACKEND: &str = "OOT_METAL_BACKEND";
/// Environment variable carrying the 64-hex Apple Metal shader cache key (`U07`).
pub const ENV_METAL_CACHE_KEY: &str = "OOT_METAL_CACHE_KEY";
/// Environment variable carrying deterministic Apple Metal `metal -c` compile flags (`U07`).
pub const ENV_METAL_COMPILE_FLAGS: &str = "OOT_METAL_COMPILE_FLAGS";
/// All Apple Metal `U07` runtime environment keys managed by [`RuntimeInvocation`].
/// Environment variable passing the active controller family (`switch|xbox|playstation|deck|generic`) to the runtime (`M5`, `M8`).
pub const ENV_PAD_KIND: &str = "OOT_PAD_KIND";
/// Environment variable passing the confirm-button layout policy (`auto|xbox|console`) to the runtime (`M5`, `M8`).
pub const ENV_PAD_LAYOUT: &str = "OOT_PAD_LAYOUT";
/// Canonical C-ABI controller family tokens accepted by [`RuntimeInvocation::with_controller_prompts`].
pub const VALID_PAD_KIND_TOKENS: [&str; 5] = ["switch", "xbox", "playstation", "deck", "generic"];
/// Canonical confirm-button layout tokens accepted by [`RuntimeInvocation::with_controller_prompts`].
pub const VALID_PAD_LAYOUT_TOKENS: [&str; 3] = ["auto", "xbox", "console"];
pub const MANAGED_METAL_ENV_KEYS: [&str; 3] = [
    ENV_METAL_BACKEND,
    ENV_METAL_CACHE_KEY,
    ENV_METAL_COMPILE_FLAGS,
];
/// Environment variable controlling RADV / Vulkan serial GPU pass-timing capture (`#169`).
pub const ENV_RX_VK_PASS_TIMING: &str = "RX_VK_PASS_TIMING";
/// Legacy alias for GPU pass profiling, always scrubbed so it never conflicts with `RX_VK_PASS_TIMING`.
pub const ENV_RX_VK_GPU_PROFILE: &str = "RX_VK_GPU_PROFILE";
/// Environment variable passing the requested/active stereoscopic 3D SBS mode (`off|auto|full_sbs|half_sbs`).
pub const ENV_STEREO_MODE: &str = "OOT_STEREO_MODE";
/// Environment variable controlling automatic 2D/3D SBS video asset swapping (`0|1`).
pub const ENV_SBS_VIDEO_SWAP: &str = "OOT_SBS_VIDEO_SWAP";
/// Environment variable reporting whether XREAL AR glasses were detected (`0|1`).
pub const ENV_XREAL_DETECTED: &str = "OOT_XREAL_DETECTED";
/// All stereoscopic 3D SBS and XREAL environment keys managed by [`RuntimeInvocation`].
pub const MANAGED_STEREO_ENV_KEYS: [&str; 3] =
    [ENV_STEREO_MODE, ENV_SBS_VIDEO_SWAP, ENV_XREAL_DETECTED];
/// Canonical lowercase tokens accepted for `OOT_STEREO_MODE`.
pub const VALID_STEREO_MODE_TOKENS: [&str; 4] = ["off", "auto", "full_sbs", "half_sbs"];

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
    /// One of the Apple Metal `U07` runtime environment values is invalid.
    InvalidMetalEnv,
    /// Controller prompt kind or confirm-layout token is not one of the canonical C-ABI words.
    InvalidControllerPromptEnv,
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
            Self::InvalidMetalEnv => f.write_str(
                "Apple Metal runtime environment values must be valid, single-line ASCII",
            ),
            Self::InvalidControllerPromptEnv => f.write_str(
                "controller prompt environment values must match canonical pad kind and layout tokens",
            ),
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

/// Opt-in serial GPU pass-timing capture level for `RX_VK_PASS_TIMING` (`#169`).
///
/// Always scrubbed by default so normal gameplay never triggers serial `gprof_on()` replay.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PassTimingLevel {
    /// Emits `RX_VK_PASS_TIMING=1` (per-pass summary).
    Summary,
    /// Emits `RX_VK_PASS_TIMING=2` (per-draw detail).
    PerDraw,
}

impl PassTimingLevel {
    /// Returns the environment variable value for this capture level (`"1"` or `"2"`).
    pub const fn env_value(self) -> &'static str {
        match self {
            Self::Summary => "1",
            Self::PerDraw => "2",
        }
    }
}

/// Optional Apple Metal `U07` runtime environment bindings for [`RuntimeInvocation`].
///
/// Defaults to all `None` so existing non-Metal callers remain 100% backwards-compatible and
/// stale `OOT_METAL_*` variables are scrubbed from both `relink_env.txt` and `env_remove`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MetalInvocationConfig {
    /// `OOT_METAL_BACKEND` (for example, `"metal"`).
    pub metal_backend: Option<String>,
    /// `OOT_METAL_CACHE_KEY` (64 lowercase hexadecimal characters).
    pub metal_cache_key: Option<String>,
    /// `OOT_METAL_COMPILE_FLAGS` (deterministic `metal -c` compile flag string).
    pub metal_compile_flags: Option<String>,
}

/// Optional adaptive controller-prompt and positional confirm-layout bindings for [`RuntimeInvocation`].
///
/// Mirrors `universal_core::pad::{PadKind, Layout}` C-ABI tokens so both the launcher and the
/// runtime select matching Xbox (`A/B/X/Y`), PlayStation/PS5 (`Cross/Circle/Square/Triangle`),
/// Switch (`B/A/Y/X`), or Steam Deck prompts by physical button location.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ControllerPromptConfig {
    /// Active controller family (`"switch"`, `"xbox"`, `"playstation"`, `"deck"`, or `"generic"`).
    pub pad_kind: Option<String>,
    /// Active confirm-button layout (`"auto"`, `"xbox"`, or `"console"`).
    pub pad_layout: Option<String>,
}

/// Stereoscopic 3D SBS and XREAL detection environment bindings for [`RuntimeInvocation`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StereoInvocationConfig {
    /// Requested or resolved stereo SBS mode (`Off` by default).
    pub stereo_mode: StereoMode,
    /// Whether automatic 2D/3D SBS video swapping is enabled (`true` by default).
    pub sbs_video_swap: bool,
    /// Optional XREAL AR glasses detection result propagated as `OOT_XREAL_DETECTED=0|1`.
    pub xreal_detected: Option<bool>,
}

impl Default for StereoInvocationConfig {
    /// Defaults to stereo off, SBS video auto-swap enabled, and no XREAL override.
    fn default() -> Self {
        Self {
            stereo_mode: StereoMode::Off,
            sbs_video_swap: true,
            xreal_detected: None,
        }
    }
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

    /// Builds the invocation from `config` and optional Apple Metal `U07` runtime bindings,
    /// keeping `RELINK_NO_UPDATE_CHECK=1` forced and scrubbing any unset `OOT_METAL_*` keys.
    pub fn from_config(
        config: &RuntimeLaunchConfig,
        executable: &Path,
        user_dir: &Path,
        metal: Option<&MetalInvocationConfig>,
    ) -> Result<Self, InvocationError> {
        let inv = Self::build(config, executable, user_dir, false)?;
        match metal {
            Some(metal_cfg) => inv.with_metal_env(metal_cfg),
            None => Ok(inv),
        }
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
        options.push(IniEdit::set(
            "button_prompts",
            config.button_prompts().ini_value(),
        ));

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
        // Remove stale HOS_BUTTON_PROMPTS overrides so relink_options.ini and live in-game
        // Insert-menu prompt mode changes remain authoritative.
        env_file.push(IniEdit::remove(crate::ENV_HOS_BUTTON_PROMPTS));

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
        // Scrub Apple Metal U07 keys unless explicitly configured via `with_metal_env`.
        for key in MANAGED_METAL_ENV_KEYS {
            env_file.push(IniEdit::remove(key));
        }
        // Always scrub GPU pass-timing keys by default so normal gameplay never hits serial replay.
        env_file.push(IniEdit::remove(ENV_RX_VK_PASS_TIMING));
        env_file.push(IniEdit::remove(ENV_RX_VK_GPU_PROFILE));
        // Propagate stereoscopic 3D SBS settings or scrub stale stereo env keys when Off.
        match config.stereo_mode() {
            StereoMode::Off => {
                for key in MANAGED_STEREO_ENV_KEYS {
                    env_file.push(IniEdit::remove(key));
                }
            }
            mode => {
                env_file.push(IniEdit::set(ENV_STEREO_MODE, mode.as_env_str()));
                env_file.push(IniEdit::set(
                    ENV_SBS_VIDEO_SWAP,
                    if config.sbs_video_swap() { "1" } else { "0" },
                ));
                env_file.push(IniEdit::remove(ENV_XREAL_DETECTED));
            }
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

    /// Opts into serial GPU pass-timing capture (`#169`) by setting `RX_VK_PASS_TIMING=1` or `2`
    /// while keeping the legacy alias `RX_VK_GPU_PROFILE` scrubbed so there is never a conflicting pair.
    pub fn with_pass_timing(mut self, level: PassTimingLevel) -> Self {
        let value = level.env_value().to_owned();
        for key in [ENV_RX_VK_PASS_TIMING, ENV_RX_VK_GPU_PROFILE] {
            self.env_file_edits.retain(|e| e.key != key);
            self.env.retain(|(k, _)| k != key);
            self.env_remove.retain(|k| k != key);
        }
        self.env_file_edits
            .push(IniEdit::set(ENV_RX_VK_PASS_TIMING, &value));
        self.env.push((ENV_RX_VK_PASS_TIMING.to_owned(), value));
        self.env_file_edits
            .push(IniEdit::remove(ENV_RX_VK_GPU_PROFILE));
        self.env_remove.push(ENV_RX_VK_GPU_PROFILE.to_owned());
        self.env_file_edits.sort_by(|a, b| a.key.cmp(&b.key));
        self.env.sort();
        self.env_remove.sort();
        self
    }

    /// Applies optional adaptive controller-prompt and positional confirm-layout bindings
    /// (`OOT_PAD_KIND`, `OOT_PAD_LAYOUT`) for the game runtime and setup-extracted `prompts/`.
    ///
    /// When a field is `Some`, validates it against [`VALID_PAD_KIND_TOKENS`] /
    /// [`VALID_PAD_LAYOUT_TOKENS`] and writes it to `relink_env.txt` and `env`; when `None`,
    /// scrubs any stale value from both `relink_env.txt` and `env_remove`.
    pub fn with_controller_prompts(
        mut self,
        prompts: &ControllerPromptConfig,
    ) -> Result<Self, InvocationError> {
        if let Some(kind) = &prompts.pad_kind {
            if !VALID_PAD_KIND_TOKENS.contains(&kind.as_str()) {
                return Err(InvocationError::InvalidControllerPromptEnv);
            }
        }
        if let Some(layout) = &prompts.pad_layout {
            if !VALID_PAD_LAYOUT_TOKENS.contains(&layout.as_str()) {
                return Err(InvocationError::InvalidControllerPromptEnv);
            }
        }
        for (key, val) in [
            (ENV_PAD_KIND, prompts.pad_kind.clone()),
            (ENV_PAD_LAYOUT, prompts.pad_layout.clone()),
        ] {
            self.env_file_edits.retain(|e| e.key != key);
            self.env.retain(|(k, _)| k != key);
            self.env_remove.retain(|k| k != key);
            match val {
                Some(v) => {
                    self.env_file_edits.push(IniEdit::set(key, &v));
                    self.env.push((key.to_owned(), v));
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

    /// Applies optional Apple Metal `U07` runtime environment bindings (`OOT_METAL_BACKEND`,
    /// `OOT_METAL_CACHE_KEY`, `OOT_METAL_COMPILE_FLAGS`), scrubbing any unset keys and preserving
    /// `RELINK_NO_UPDATE_CHECK=1`.
    pub fn with_metal_env(
        mut self,
        metal: &MetalInvocationConfig,
    ) -> Result<Self, InvocationError> {
        if let Some(backend) = &metal.metal_backend {
            if backend.is_empty()
                || backend.len() > 64
                || !backend
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            {
                return Err(InvocationError::InvalidMetalEnv);
            }
        }
        if let Some(cache_key) = &metal.metal_cache_key {
            if cache_key.len() != 64
                || !cache_key
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Err(InvocationError::InvalidMetalEnv);
            }
        }
        if let Some(flags) = &metal.metal_compile_flags {
            if flags.is_empty()
                || flags.len() > 1024
                || !flags.bytes().all(|b| b.is_ascii() && !b.is_ascii_control())
            {
                return Err(InvocationError::InvalidMetalEnv);
            }
        }

        let entries = [
            (ENV_METAL_BACKEND, metal.metal_backend.clone()),
            (ENV_METAL_CACHE_KEY, metal.metal_cache_key.clone()),
            (ENV_METAL_COMPILE_FLAGS, metal.metal_compile_flags.clone()),
        ];
        for (key, value) in entries {
            self.env_file_edits.retain(|e| e.key != key);
            self.env.retain(|(k, _)| k != key);
            self.env_remove.retain(|k| k != key);
            match value {
                Some(v) => {
                    self.env_file_edits.push(IniEdit::set(key, &v));
                    self.env.push((key.to_owned(), v));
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

    /// Applies stereoscopic 3D SBS and XREAL detection environment bindings (`OOT_STEREO_MODE`,
    /// `OOT_SBS_VIDEO_SWAP`, `OOT_XREAL_DETECTED`), scrubbing all stereo keys whenever
    /// `stereo.stereo_mode` is [`StereoMode::Off`] and keeping `RELINK_NO_UPDATE_CHECK=1` untouched.
    pub fn with_stereo_env(mut self, stereo: &StereoInvocationConfig) -> Self {
        let entries: [(&str, Option<String>); 3] = if stereo.stereo_mode == StereoMode::Off {
            [
                (ENV_STEREO_MODE, None),
                (ENV_SBS_VIDEO_SWAP, None),
                (ENV_XREAL_DETECTED, None),
            ]
        } else {
            [
                (
                    ENV_STEREO_MODE,
                    Some(stereo.stereo_mode.as_env_str().to_owned()),
                ),
                (
                    ENV_SBS_VIDEO_SWAP,
                    Some(if stereo.sbs_video_swap { "1" } else { "0" }.to_owned()),
                ),
                (
                    ENV_XREAL_DETECTED,
                    stereo
                        .xreal_detected
                        .map(|d| if d { "1" } else { "0" }.to_owned()),
                ),
            ]
        };

        for (key, value) in entries {
            self.env_file_edits.retain(|e| e.key != key);
            self.env.retain(|(k, _)| k != key);
            self.env_remove.retain(|k| k != key);
            match value {
                Some(v) => {
                    self.env_file_edits.push(IniEdit::set(key, &v));
                    self.env.push((key.to_owned(), v));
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
        self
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

#[cfg(test)]
mod metal_env_tests {
    use super::*;

    fn abs_test_paths() -> (PathBuf, PathBuf) {
        #[cfg(windows)]
        {
            (
                PathBuf::from(r"C:\oot-test\relink-game.exe"),
                PathBuf::from(r"C:\oot-test\user"),
            )
        }
        #[cfg(not(windows))]
        {
            (
                PathBuf::from("/oot-test/relink-game"),
                PathBuf::from("/oot-test/user"),
            )
        }
    }

    #[test]
    fn default_invocation_scrubs_metal_env_keys_and_keeps_update_check_off() {
        let (exe, user) = abs_test_paths();
        let inv =
            RuntimeInvocation::from_config(&RuntimeLaunchConfig::default(), &exe, &user, None)
                .expect("default invocation should succeed");
        assert!(inv
            .env
            .iter()
            .any(|(k, v)| k == "RELINK_NO_UPDATE_CHECK" && v == "1"));
        for key in MANAGED_METAL_ENV_KEYS {
            assert!(
                inv.env_remove.iter().any(|k| k == key),
                "missing scrub for {key}"
            );
            assert!(!inv.env.iter().any(|(k, _)| k == key));
        }
    }

    #[test]
    fn metal_invocation_emits_configured_keys_and_scrubs_unset_ones() {
        let (exe, user) = abs_test_paths();
        let key_hex = "ab".repeat(32);
        let metal = MetalInvocationConfig {
            metal_backend: Some("metal".to_owned()),
            metal_cache_key: Some(key_hex.clone()),
            metal_compile_flags: None,
        };
        let inv = RuntimeInvocation::from_config(
            &RuntimeLaunchConfig::default(),
            &exe,
            &user,
            Some(&metal),
        )
        .expect("metal invocation should succeed");

        assert!(inv
            .env
            .iter()
            .any(|(k, v)| k == "RELINK_NO_UPDATE_CHECK" && v == "1"));
        assert!(inv
            .env
            .iter()
            .any(|(k, v)| k == ENV_METAL_BACKEND && v == "metal"));
        assert!(inv
            .env
            .iter()
            .any(|(k, v)| k == ENV_METAL_CACHE_KEY && v == &key_hex));
        assert!(inv.env_remove.iter().any(|k| k == ENV_METAL_COMPILE_FLAGS));
        assert!(!inv.env_remove.iter().any(|k| k == ENV_METAL_BACKEND));
    }

    #[test]
    fn invocation_writes_button_prompts_ini_and_scrubs_stale_env() {
        let (exe, user) = abs_test_paths();
        for mode in [
            crate::ButtonPromptsMode::Auto,
            crate::ButtonPromptsMode::Nintendo,
            crate::ButtonPromptsMode::Xbox,
            crate::ButtonPromptsMode::PlayStation,
        ] {
            let cfg = RuntimeLaunchConfig::default().with_button_prompts(mode);
            let inv = RuntimeInvocation::new(&cfg, &exe, &user).unwrap();
            assert!(
                inv.options_ini_edits
                    .contains(&IniEdit::set("button_prompts", mode.ini_value())),
                "missing button_prompts={} for {mode:?}",
                mode.ini_value()
            );
            assert!(inv
                .env_remove
                .iter()
                .any(|k| k == crate::ENV_HOS_BUTTON_PROMPTS));
            assert!(!inv
                .env
                .iter()
                .any(|(k, _)| k == crate::ENV_HOS_BUTTON_PROMPTS));
        }
    }

    #[test]
    fn metal_invocation_rejects_invalid_hex_and_control_bytes() {
        let (exe, user) = abs_test_paths();
        let bad_key = MetalInvocationConfig {
            metal_backend: Some("metal".to_owned()),
            metal_cache_key: Some("NOT_HEX".to_owned()),
            metal_compile_flags: None,
        };
        assert_eq!(
            RuntimeInvocation::from_config(
                &RuntimeLaunchConfig::default(),
                &exe,
                &user,
                Some(&bad_key),
            )
            .unwrap_err(),
            InvocationError::InvalidMetalEnv
        );

        let bad_flags = MetalInvocationConfig {
            metal_backend: Some("metal".to_owned()),
            metal_cache_key: None,
            metal_compile_flags: Some("-O1\nINJECT=1".to_owned()),
        };
        assert_eq!(
            RuntimeInvocation::from_config(
                &RuntimeLaunchConfig::default(),
                &exe,
                &user,
                Some(&bad_flags),
            )
            .unwrap_err(),
            InvocationError::InvalidMetalEnv
        );
    }

    #[test]
    fn controller_prompts_emit_canonical_pad_kind_and_reject_unknown_tokens() {
        let (exe, user) = abs_test_paths();
        let inv = RuntimeInvocation::new(&RuntimeLaunchConfig::default(), &exe, &user)
            .unwrap()
            .with_controller_prompts(&ControllerPromptConfig {
                pad_kind: Some("playstation".to_owned()),
                pad_layout: Some("auto".to_owned()),
            })
            .unwrap();
        assert!(inv
            .env
            .iter()
            .any(|(k, v)| k == ENV_PAD_KIND && v == "playstation"));
        assert!(inv
            .env
            .iter()
            .any(|(k, v)| k == ENV_PAD_LAYOUT && v == "auto"));

        let bad = RuntimeInvocation::new(&RuntimeLaunchConfig::default(), &exe, &user)
            .unwrap()
            .with_controller_prompts(&ControllerPromptConfig {
                pad_kind: Some("ps9".to_owned()),
                pad_layout: None,
            });
        assert_eq!(
            bad.unwrap_err(),
            InvocationError::InvalidControllerPromptEnv
        );
    }

    #[test]
    fn stereo_env_scrubs_by_default_and_propagates_validated_settings_keeping_r11() {
        let (exe, user) = abs_test_paths();
        let default_inv =
            RuntimeInvocation::new(&RuntimeLaunchConfig::default(), &exe, &user).unwrap();
        assert!(default_inv
            .env
            .iter()
            .any(|(k, v)| k == "RELINK_NO_UPDATE_CHECK" && v == "1"));
        for key in MANAGED_STEREO_ENV_KEYS {
            assert!(default_inv.env_remove.iter().any(|k| k == key));
            assert!(!default_inv.env.iter().any(|(k, _)| k == key));
        }

        let cfg = RuntimeLaunchConfig::default()
            .with_stereo_mode(StereoMode::Auto)
            .with_sbs_video_swap(false);
        let auto_inv = RuntimeInvocation::new(&cfg, &exe, &user).unwrap();
        assert!(auto_inv
            .env
            .iter()
            .any(|(k, v)| k == ENV_STEREO_MODE && v == "auto"));
        assert!(auto_inv
            .env
            .iter()
            .any(|(k, v)| k == ENV_SBS_VIDEO_SWAP && v == "0"));
        assert!(auto_inv.env_remove.iter().any(|k| k == ENV_XREAL_DETECTED));
        assert!(auto_inv
            .env
            .iter()
            .any(|(k, v)| k == "RELINK_NO_UPDATE_CHECK" && v == "1"));

        let xreal_inv = auto_inv.with_stereo_env(&StereoInvocationConfig {
            stereo_mode: StereoMode::FullSbs,
            sbs_video_swap: true,
            xreal_detected: Some(true),
        });
        assert!(xreal_inv
            .env
            .iter()
            .any(|(k, v)| k == ENV_STEREO_MODE && v == "full_sbs"));
        assert!(xreal_inv
            .env
            .iter()
            .any(|(k, v)| k == ENV_SBS_VIDEO_SWAP && v == "1"));
        assert!(xreal_inv
            .env
            .iter()
            .any(|(k, v)| k == ENV_XREAL_DETECTED && v == "1"));
        assert!(xreal_inv
            .env
            .iter()
            .any(|(k, v)| k == "RELINK_NO_UPDATE_CHECK" && v == "1"));
        assert!(!xreal_inv.env_remove.iter().any(|k| k == ENV_XREAL_DETECTED));

        // Even if XREAL hardware is detected, StereoMode::Off scrubs all stereo & XREAL keys.
        let off_with_xreal = xreal_inv.with_stereo_env(&StereoInvocationConfig {
            stereo_mode: StereoMode::Off,
            sbs_video_swap: true,
            xreal_detected: Some(true),
        });
        for key in MANAGED_STEREO_ENV_KEYS {
            assert!(off_with_xreal.env_remove.iter().any(|k| k == key));
            assert!(!off_with_xreal.env.iter().any(|(k, _)| k == key));
        }
    }
}
