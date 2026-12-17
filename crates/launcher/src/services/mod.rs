//! Launcher application services (settings persistence, setup orchestration, and Steam integration).

pub mod settings;
pub mod setup;
#[cfg(target_os = "linux")]
pub mod setup_production;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub mod setup_production_android;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub mod setup_production_macos;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub mod setup_production_windows;
pub mod steam;

#[cfg(target_os = "macos")]
pub mod setup_production {
    //! macOS Apple Silicon (`arm64`) binding for [`ProductionSetupService`] backed by
    //! [`super::setup_production_macos`]. Physical Apple Silicon hardware acceptance remains gated on `M16`.

    pub use super::setup_production_macos::{
        MacosProductionSetupConfig as ProductionSetupConfig,
        MacosProductionSetupReport as ProductionSetupReport,
        MacosProductionSetupService as ProductionSetupService,
        MacosRuntimeShaderPrepHook as RuntimeShaderPrepHook,
    };
}

#[cfg(windows)]
pub mod setup_production {
    //! Windows binding for [`ProductionSetupService`] backed by [`super::setup_production_windows`].

    pub use super::setup_production_windows::{
        WindowsProductionSetupConfig as ProductionSetupConfig,
        WindowsProductionSetupReport as ProductionSetupReport,
        WindowsProductionSetupService as ProductionSetupService,
        WindowsRuntimeShaderPrepHook as RuntimeShaderPrepHook,
    };
}

#[cfg(target_os = "android")]
pub mod setup_production {
    //! Android ARM64 (`aarch64-linux-android24+`) binding for [`ProductionSetupService`] backed by
    //! [`super::setup_production_android`]. Physical SM-X840 `:compiler` APK proof and hardware
    //! acceptance remain gated on `M15`, `M18`, and `#198`.

    pub use super::setup_production_android::{
        AndroidProductionSetupConfig as ProductionSetupConfig,
        AndroidProductionSetupReport as ProductionSetupReport,
        AndroidProductionSetupService as ProductionSetupService,
        AndroidRuntimeShaderPrepHook as RuntimeShaderPrepHook,
    };
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
pub mod setup_production {
    //! Unsupported-host stub for [`ProductionSetupService`].
    //!
    //! ## Remaining / Implementation Guide
    //!
    //! - **Implemented today**: Linux (`setup_production.rs`), Windows
    //!   (`setup_production_windows.rs`), and macOS Apple Silicon (`setup_production_macos.rs`;
    //!   physical Apple Silicon hardware acceptance remains gated on `M16`) wire
    //!   `ProductionSetupService` and `RuntimeShaderPrepHook`. All other targets hit this stub
    //!   returning `SetupServiceError::UnsupportedOnHost` and export no `RuntimeShaderPrepHook`.
    //! - **Missing (`U04` / `M17` / `M18` / `U11` / `U12` / `#198`)**:
    //!   1. **iOS / iPadOS (`M17` / `U11`)**: On-device C++ compilation is not used;
    //!      wire Mac-built / cable-provisioned artifact verification and `.mobileprovision`
    //!      7-day renewal/re-sign flow (`#325` helpers) instead of a local compiler step.
    //!   2. **Android (`M18` / `U12` / `#198`)**: Add `setup_production_android.rs`
    //!      exporting `AndroidProductionSetupService` and `AndroidRuntimeShaderPrepHook`
    //!      invoking the app-local compiler (`:compiler` / NDK sandboxed pipeline) to
    //!      produce `librelink_game.so`, verified via `validate_android_elf_aarch64`.
    //! - **Invariants to preserve**:
    //!   - Redact all host paths (`M10`) in `SetupServiceError` and progress messages.
    //!   - Enforce `RELINK_NO_UPDATE_CHECK=1` (`R11`) during any shader warmup launch.
    //!   - Never follow symlinks / reparse points; gate platform modules so Linux host
    //!     `cargo clippy --all-targets -- -D warnings` stays clean.

    use super::setup::{
        SetupOutcome, SetupRequest, SetupService, SetupServiceError, SetupUpdate, ShaderPrepHook,
    };

    /// Stub configuration for hosts where production setup is not yet wired.
    #[derive(Clone, Debug, Default, Eq, PartialEq)]
    pub struct ProductionSetupConfig;

    /// Stub production setup service for hosts where production setup is not yet wired.
    #[derive(Debug, Default)]
    pub struct ProductionSetupService {
        _private: (),
    }

    impl ProductionSetupService {
        /// Creates a stub setup service that always returns [`SetupServiceError::UnsupportedOnHost`].
        pub const fn new(_config: ProductionSetupConfig) -> Self {
            Self { _private: () }
        }

        /// Creates a stub setup service ignoring the shader warmup hook.
        pub fn with_shader_prep_hook(
            _config: ProductionSetupConfig,
            _hook: Box<dyn ShaderPrepHook>,
        ) -> Self {
            Self { _private: () }
        }

        /// Returns `None` on targets where production setup is unsupported.
        pub fn last_generation(&self) -> Option<std::path::PathBuf> {
            None
        }
    }

    impl SetupService for ProductionSetupService {
        /// Returns [`SetupServiceError::UnsupportedOnHost`] on unsupported targets.
        fn run_setup(
            &mut self,
            _request: &SetupRequest,
            _on_update: &mut dyn FnMut(SetupUpdate),
        ) -> Result<SetupOutcome, SetupServiceError> {
            Err(SetupServiceError::UnsupportedOnHost)
        }
    }
}

pub use settings::{SettingsService, SettingsServiceError, SettingsStore};
pub use setup::{
    NoopShaderPrepHook, SetupOutcome, SetupRequest, SetupService, SetupServiceError, SetupUpdate,
    ShaderPrepContext, ShaderPrepError, ShaderPrepHook, ShaderPrepReport, SyntheticScenario,
    SyntheticSetupService,
};
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub use setup_production::{
    ProductionSetupConfig, ProductionSetupReport, ProductionSetupService, RuntimeShaderPrepHook,
};
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
pub use setup_production::{ProductionSetupConfig, ProductionSetupService};
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub use setup_production_android::{
    AndroidCpmProvisionConfig, AndroidProductionSetupConfig, AndroidProductionSetupReport,
    AndroidProductionSetupService, AndroidRuntimeShaderPrepHook,
};
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub use setup_production_macos::{
    MacosCpmProvisionConfig, MacosProductionSetupConfig, MacosProductionSetupReport,
    MacosProductionSetupService, MacosRuntimeShaderPrepHook,
};
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub use setup_production_windows::{
    WindowsCpmProvisionConfig, WindowsProductionSetupConfig, WindowsProductionSetupReport,
    WindowsProductionSetupService, WindowsRuntimeShaderPrepHook,
};
pub use steam::{
    SteamActionOutcome, SteamAddOutcome, SteamConfig, SteamRemoveOutcome, SteamService,
    SteamServiceError, SteamStatusOutcome, SteamUpsertAction, SteamUserAddOutcome,
    SteamUserRemoveOutcome, SteamUserStatus,
};

#[cfg(all(
    test,
    not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))
))]
mod tests {
    use super::*;
    use oot_contracts::setup_progress::SetupProgress;
    use oot_contracts::ToolchainConsent;

    #[test]
    fn production_setup_stub_reports_unsupported_on_non_desktop_hosts() {
        let mut svc = ProductionSetupService::new(ProductionSetupConfig);
        let attempt = SetupProgress::new().attempt();
        let err = svc
            .run_setup(
                &SetupRequest::synthetic(attempt, ToolchainConsent::Granted),
                &mut |_| {},
            )
            .unwrap_err();
        assert_eq!(err, SetupServiceError::UnsupportedOnHost);
    }
}
