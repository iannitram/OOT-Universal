//! Session runner for the Linux/SteamOS, macOS, Android, and Windows legs: owns the save
//! lock, the sync steps around a launch, and the runtime's lifetime.
//!
//! ## Remaining / Implementation Guide
//!
//! - **Implemented today**: Linux/SteamOS (`lifecycle`), macOS (`macos_lifecycle`),
//!   Android (`android_lifecycle`), and Windows (`windows_lifecycle`) Continue session
//!   runners with `SaveRootLock`, `PersistedSaveRelaySession`, `R14` backup pruning, and
//!   `M10` host-path redaction.

mod common;

pub use common::{
    build_scrubbed_child_env, is_managed_stereo_env_key, is_valid_stereo_env_binding,
    scrub_stereo_env, validated_stereo_env_from_invocation, ENV_SBS_VIDEO_SWAP, ENV_STEREO_MODE,
    ENV_XREAL_DETECTED, MANAGED_STEREO_ENV_KEYS,
};

#[cfg(target_os = "linux")]
mod lifecycle;

#[cfg(target_os = "linux")]
pub use lifecycle::{
    classify_exit, linux_vulkan_upscaling_env, run_continue, ExitClass, RunError, SessionReport,
    SessionRequest,
};

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod macos_lifecycle;

#[cfg(target_os = "macos")]
pub use macos_lifecycle::{
    classify_macos_exit, macos_metalfx_upscaling_env, redact_host_paths, run_macos_continue,
    run_macos_continue_with_env, MacosContinueConfig, MacosContinueOutcome, MacosRunError,
    MacosRuntimeExit, MacosSessionLayout, MacosSessionLayoutError,
};

#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod android_lifecycle;

#[cfg(target_os = "android")]
pub use android_lifecycle::{
    android_vulkan_upscaling_env, classify_android_exit, redact_host_paths, run_android_continue,
    run_android_continue_with_env, AndroidContinueConfig, AndroidContinueOutcome, AndroidRunError,
    AndroidRuntimeExit, AndroidSessionLayout, AndroidSessionLayoutError,
};

#[cfg(any(target_os = "linux", windows))]
pub mod windows_lifecycle;

#[cfg(windows)]
pub use windows_lifecycle::{
    classify_windows_exit, run_windows_continue, run_windows_continue_with_env, WindowsExitClass,
    WindowsRunError, WindowsSessionLayout, WindowsSessionLayoutError, WindowsSessionReport,
    WindowsSessionRequest,
};

/// Session run-log recording, `M10` redaction, panic hook, and bug-report ZIP helpers (`Wave 28.2`).
pub mod session_diagnostics;

/// Validated `(env_set, env_remove)` environment overlay bindings for upscaling and frame pacing.
pub type UpscalingEnvOverlay = (Vec<(&'static str, String)>, Vec<&'static str>);
