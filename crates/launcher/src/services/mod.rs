//! Launcher application services (settings persistence, setup orchestration, and Steam integration).

pub mod settings;
pub mod setup;
#[cfg(target_os = "linux")]
pub mod setup_production;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub mod setup_production_windows;
pub mod steam;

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

#[cfg(not(any(target_os = "linux", windows)))]
pub mod setup_production {
    //! Unsupported-host stub for [`ProductionSetupService`].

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
#[cfg(any(target_os = "linux", windows))]
pub use setup_production::{
    ProductionSetupConfig, ProductionSetupReport, ProductionSetupService, RuntimeShaderPrepHook,
};
#[cfg(not(any(target_os = "linux", windows)))]
pub use setup_production::{ProductionSetupConfig, ProductionSetupService};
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

#[cfg(all(test, not(any(target_os = "linux", windows))))]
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
