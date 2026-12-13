//! How [`RuntimeLaunchConfig`] reaches the pinned ProjectReLink runtime.
//!
//! The runtime's argv is `[image.bin] [--romfs <dir>] [--user <dir>] [--trace]
//! [--prepare-shaders]`; any other token is taken as the image path. Settings
//! therefore travel as `relink_options.ini` keys, `relink_env.txt` lines and
//! process environment, and argv carries only the image and the save folder.
//!
//! Mapping (provisional, owner to confirm: R10 settings mapping, R11 update
//! check):
//! - Native resolution: render scale `resolution=1` (100%). Explicit sizes also
//!   set `HOS_WINDOW_SIZE=<w>x<h>` (the runtime ignores sizes under 64).
//! - Upscaler off: `upscaling=0`; platform default: `upscaling=1` (Catmull-Rom).
//! - 60 FPS: `HOS_FPS_CAP=0`, 30 FPS: `HOS_FPS_CAP=30`; `HOS_FPS_UNLOCKED=0`.
//! - Extras off forces `frame_generation=0`; extras on leaves the key alone.
//! - `RELINK_NO_UPDATE_CHECK=1` keeps the base's own update offer off.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use crate::launch_config::{LaunchFrameCap, LaunchResolution, LaunchUpscaler};
use crate::options_ini::{apply_file, IniEdit};
use crate::RuntimeLaunchConfig;

/// Image name the runtime opens, relative to its working folder.
pub const IMAGE_NAME: &str = "image.bin";
const OPTIONS_INI: &str = "relink_options.ini";
const ENV_FILE: &str = "relink_env.txt";
/// Smallest window side the runtime accepts (`host/display.c`).
const MIN_WINDOW_SIDE: u32 = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvocationError {
    /// The executable path is relative or has no parent folder or file name.
    RelativeExecutable,
    /// The save folder path is relative.
    RelativeUserDir,
}

impl fmt::Display for InvocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RelativeExecutable => f.write_str("runtime executable path must be absolute"),
            Self::RelativeUserDir => f.write_str("save folder path must be absolute"),
        }
    }
}

impl std::error::Error for InvocationError {}

/// Everything needed to start the pinned runtime with the player's settings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeInvocation {
    pub executable: PathBuf,
    /// The executable's folder: the runtime finds its image and both files here.
    pub cwd: PathBuf,
    /// `image.bin --user <save folder>` and nothing else.
    pub args: Vec<OsString>,
    /// Environment to set on the process, sorted by name.
    pub env: Vec<(String, String)>,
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
        let cwd = match (executable.is_absolute(), executable.parent()) {
            (true, Some(parent)) if executable.file_name().is_some() => parent.to_path_buf(),
            _ => return Err(InvocationError::RelativeExecutable),
        };
        if !user_dir.is_absolute() {
            return Err(InvocationError::RelativeUserDir);
        }

        let mut options = vec![IniEdit::set(
            "resolution",
            "1", // native render scale; explicit sizes change the window instead
        )];
        options.push(IniEdit::set(
            "upscaling",
            match config.upscaler() {
                LaunchUpscaler::Off => "0",
                LaunchUpscaler::PlatformDefault => "1",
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
        match config.resolution() {
            LaunchResolution::Explicit { width, height }
                if width.get() >= MIN_WINDOW_SIDE && height.get() >= MIN_WINDOW_SIDE =>
            {
                env_file.push(IniEdit::set(
                    "HOS_WINDOW_SIZE",
                    &format!("{}x{}", width.get(), height.get()),
                ));
            }
            _ => env_file.push(IniEdit::remove("HOS_WINDOW_SIZE")),
        }
        env_file.sort_by(|a, b| a.key.cmp(&b.key));

        let mut env: Vec<(String, String)> = env_file
            .iter()
            .filter_map(|e| e.value.clone().map(|v| (e.key.clone(), v)))
            .collect();
        env.sort();

        Ok(Self {
            executable: executable.to_path_buf(),
            options_ini_path: cwd.join(OPTIONS_INI),
            env_file_path: cwd.join(ENV_FILE),
            cwd,
            args: vec![
                OsString::from(IMAGE_NAME),
                OsString::from("--user"),
                user_dir.as_os_str().to_owned(),
            ],
            env,
            options_ini_edits: options,
            env_file_edits: env_file,
        })
    }

    /// Merges the settings into `relink_options.ini` and `relink_env.txt`
    /// beside the executable, each replaced atomically. Run before starting
    /// the process; the runtime reads both at startup.
    pub fn write_files(&self) -> io::Result<()> {
        apply_file(&self.options_ini_path, &self.options_ini_edits)?;
        apply_file(&self.env_file_path, &self.env_file_edits)?;
        Ok(())
    }
}
