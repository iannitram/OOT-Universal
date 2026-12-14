//! Session runner for the Linux/SteamOS leg: owns the save lock, the sync
//! steps around a launch and the runtime's lifetime. Process launching is
//! Linux-only, so the crate is empty on other hosts.

#[cfg(target_os = "linux")]
mod lifecycle;

#[cfg(target_os = "linux")]
pub use lifecycle::{
    classify_exit, run_continue, ExitClass, RunError, SessionReport, SessionRequest,
};
