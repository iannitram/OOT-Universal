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
    RuntimeLaunchConfig,
};
pub use launcher_pages::{
    copy_refusal_message, AboutAction, AboutEffect, AboutError, AboutFocus, AboutSummary,
    AboutViewModel, AttributionEntry, ContinueCardSummary, ContinueViewModel, LaunchMode,
    LauncherPage, LicenseInfo, PageNavAction, PageSwitcher, SaveBackupSummary, SaveSlotSummary,
    SaveSyncFailure, SaveSyncStatus, SavesAction, SavesEffect, SavesFocus, SavesViewModel,
    SettingsAction, SettingsEffect, SettingsFocus, SettingsViewModel, SetupAction, SetupEffect,
    SetupFocus, SetupViewModel, SteamAction, SteamShortcutState, ToolchainConsent,
};
pub use settings::{FrameCap, Resolution, Settings, SettingsError, Upscaler};
pub use target::{Architecture, TargetFamily, TargetPlatform, TargetProfile, TargetProfileError};
