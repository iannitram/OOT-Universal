//! Session runner for the Linux/SteamOS, macOS, Android, and Windows legs: owns the save
//! lock, the sync steps around a launch, and the runtime's lifetime.
//!
//! ## Remaining / Implementation Guide
//!
//! - **Implemented today**: Linux/SteamOS (`lifecycle`), macOS (`macos_lifecycle`),
//!   iOS (`ios_lifecycle`), Android (`android_lifecycle`), and Windows (`windows_lifecycle`)
//!   Continue session runners with `SaveRootLock`, `PersistedSaveRelaySession`, `R14` backup
//!   pruning, and `M10` host-path redaction.
//! - **Physical Device Gate (`M17` / `U08` / `U11`)**: `ios_lifecycle` compiles and tests
//!   cross-platform on host builds; physical iPhone/iPad in-process Metal/UIKit runtime
//!   handoff and lifecycle hooks remain gated on `M17` hardware verification.
//! - **Implementation contract (`M17`)**:
//!   1. iOS/iPadOS forbids arbitrary child-process spawning (`Command::spawn`); the
//!      runner must drive an in-process Metal/UIKit runtime handoff inside the app
//!      sandbox container (`<AppContainer>/Library/Application Support/OOT-Universal`
//!      for saves/state and `Library/Caches/OOT-Universal/metal-shader-cache` for
//!      Metal caches), using the `.mobileprovision` 7-day signing expiry helpers
//!      (`#325` in `oot-platform-support`).
//!   2. Preserve the fixed session order: validate/create container layout -> acquire
//!      `SaveRootLock` -> open `PersistedSaveRelaySession` -> retry pending push ->
//!      `pre_launch` -> write runtime config -> invoke in-process runtime with
//!      `RELINK_NO_UPDATE_CHECK=1` (`R11`) and Metal/MetalFX env (`U07`, `U13`) ->
//!      classify exit (including `applicationWillResignActive` /
//!      `applicationDidEnterBackground` dirty-session termination) -> `finish_session`
//!      + best-effort `R14` backup pruning.
//!   3. Keep `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `M10` host-path
//!      redaction on all errors/outcomes, and `#[cfg(...)]` cross-target clippy
//!      discipline (zero warnings on Linux host builds).

#[cfg(target_os = "linux")]
mod lifecycle;

#[cfg(target_os = "linux")]
pub use lifecycle::{
    classify_exit, run_continue, ExitClass, RunError, SessionReport, SessionRequest,
};

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod macos_lifecycle;

#[cfg(target_os = "macos")]
pub use macos_lifecycle::{
    classify_macos_exit, redact_host_paths, run_macos_continue, run_macos_continue_with_env,
    MacosContinueConfig, MacosContinueOutcome, MacosRunError, MacosRuntimeExit, MacosSessionLayout,
    MacosSessionLayoutError,
};

#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod android_lifecycle;

#[cfg(target_os = "android")]
pub use android_lifecycle::{
    classify_android_exit, redact_host_paths, run_android_continue, run_android_continue_with_env,
    AndroidContinueConfig, AndroidContinueOutcome, AndroidRunError, AndroidRuntimeExit,
    AndroidSessionLayout, AndroidSessionLayoutError,
};

#[cfg(any(target_os = "linux", windows))]
pub mod windows_lifecycle;

#[cfg(windows)]
pub use windows_lifecycle::{
    classify_windows_exit, run_windows_continue, run_windows_continue_with_env, WindowsExitClass,
    WindowsRunError, WindowsSessionLayout, WindowsSessionLayoutError, WindowsSessionReport,
    WindowsSessionRequest,
};

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    target_os = "ios",
    windows
))]
pub mod ios_lifecycle;

#[cfg(target_os = "ios")]
pub use ios_lifecycle::{
    classify_ios_exit, redact_host_paths, run_ios_continue, run_ios_continue_with_env,
    IosContinueConfig, IosContinueOutcome, IosRunError, IosRuntimeExit, IosSessionLayout,
    IosSessionLayoutError,
};
