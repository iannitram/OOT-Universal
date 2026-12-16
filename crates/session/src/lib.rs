//! Session runner for the Linux/SteamOS and Windows x86_64 legs: owns the save
//! lock, the sync steps around a launch, and the runtime's lifetime.

#[cfg(target_os = "linux")]
mod lifecycle;

#[cfg(target_os = "linux")]
pub use lifecycle::{
    classify_exit, run_continue, ExitClass, RunError, SessionReport, SessionRequest,
};

#[cfg(any(target_os = "linux", windows))]
pub mod windows_lifecycle;

#[cfg(windows)]
pub use windows_lifecycle::{
    classify_windows_exit, run_windows_continue, run_windows_continue_with_env, WindowsExitClass,
    WindowsRunError, WindowsSessionLayout, WindowsSessionLayoutError, WindowsSessionReport,
    WindowsSessionRequest,
};
