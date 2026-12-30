//! Dependency-free data contracts shared across build and runtime components.
//!
//! These types describe syntactically valid inputs and target capabilities. They
//! do not establish that a game copy is supported or that a target can run it.

pub mod continue_session;
mod copy;
pub mod launch_config;
pub mod launcher_focus;
pub mod launcher_pages;
pub mod options_ini;
pub mod relink_invocation;
mod settings;
pub mod setup_progress;
mod target;

pub use copy::{CopyIdentity, CopyIdentityError};
pub use launch_config::{
    LaunchConfigError, LaunchFlag, LaunchFrameCap, LaunchResolution, LaunchUpscaler,
    RuntimeLaunchConfig, ENV_HOS_BUTTON_PROMPTS, ENV_OOT_METALFX_MODE, ENV_OOT_METALFX_QUALITY,
    ENV_OOT_METALFX_SHARPNESS, ENV_RX_VK_FRAME_PACING, ENV_RX_VK_FSR_QUALITY,
    ENV_RX_VK_FSR_SHARPNESS, ENV_RX_VK_UPSCALE, MANAGED_UPSCALING_ENV_KEYS,
};
pub use launcher_pages::{
    copy_refusal_message, AboutAction, AboutEffect, AboutError, AboutFocus, AboutSummary,
    AboutViewModel, AttributionEntry, ContinueCardSummary, ContinueViewModel, LaunchMode,
    LauncherPage, LicenseInfo, PageNavAction, PageSwitcher, SaveBackupSummary, SaveSlotSummary,
    SaveSyncFailure, SaveSyncStatus, SavesAction, SavesEffect, SavesFocus, SavesViewModel,
    SettingsAction, SettingsEffect, SettingsFocus, SettingsViewModel, SetupAction, SetupEffect,
    SetupFocus, SetupViewModel, SteamAction, SteamShortcutState, ToolchainConsent,
};
pub use relink_invocation::{
    PassTimingLevel, StereoInvocationConfig, ENV_RX_VK_GPU_PROFILE, ENV_RX_VK_PASS_TIMING,
    ENV_SBS_VIDEO_SWAP, ENV_STEREO_MODE, ENV_XREAL_DETECTED, MANAGED_STEREO_ENV_KEYS,
    VALID_STEREO_MODE_TOKENS,
};
pub use settings::{
    ButtonPromptsMode, FrameCap, FramePacingMode, Resolution, Settings, SettingsError, StereoMode,
    Upscaler, UpscalerMode, UpscalerQuality, UpscalingConfig, DEFAULT_UPSCALER_SHARPNESS,
    MAX_UPSCALER_SHARPNESS, SETTINGS_SCHEMA_VERSION, SETTINGS_SCHEMA_VERSION_V1,
};
pub use target::{
    Architecture, GraphicsBackend, TargetFamily, TargetPlatform, TargetProfile, TargetProfileError,
    UpscalerCapability,
};
