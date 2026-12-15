//! Launcher application services (settings persistence, setup orchestration, and Steam integration).

pub mod settings;
pub mod setup;
#[cfg(target_os = "linux")]
pub mod setup_production;
pub mod steam;

/// Non-Linux stub module mirroring the Linux `setup_production` API surface.
#[cfg(not(target_os = "linux"))]
pub mod setup_production {
    //! Non-Linux stub for [`ProductionSetupService`].

    use super::setup::{
        SetupOutcome, SetupRequest, SetupService, SetupServiceError, SetupUpdate, ShaderPrepHook,
    };

    /// Stub configuration for non-Linux targets; production setup is wired on Linux only.
    #[derive(Clone, Debug, Default, Eq, PartialEq)]
    pub struct ProductionSetupConfig;

    /// Stub production setup service for non-Linux targets.
    #[derive(Debug, Default)]
    pub struct ProductionSetupService {
        _private: (),
    }

    impl ProductionSetupService {
        /// Creates a non-Linux stub setup service that always returns [`SetupServiceError::UnsupportedOnHost`].
        pub const fn new(_config: ProductionSetupConfig) -> Self {
            Self { _private: () }
        }

        /// Creates a non-Linux stub setup service ignoring the shader warmup hook.
        pub fn with_shader_prep_hook(
            _config: ProductionSetupConfig,
            _hook: Box<dyn ShaderPrepHook>,
        ) -> Self {
            Self { _private: () }
        }

        /// Returns `None` on non-Linux targets where production setup is unsupported.
        pub fn last_generation(&self) -> Option<std::path::PathBuf> {
            None
        }
    }

    impl SetupService for ProductionSetupService {
        /// Returns [`SetupServiceError::UnsupportedOnHost`] on non-Linux targets.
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
#[cfg(target_os = "linux")]
pub use setup_production::{
    ProductionSetupConfig, ProductionSetupReport, ProductionSetupService, RuntimeShaderPrepHook,
};
#[cfg(not(target_os = "linux"))]
pub use setup_production::{ProductionSetupConfig, ProductionSetupService};
pub use steam::{
    SteamActionOutcome, SteamAddOutcome, SteamConfig, SteamRemoveOutcome, SteamService,
    SteamServiceError, SteamStatusOutcome, SteamUpsertAction, SteamUserAddOutcome,
    SteamUserRemoveOutcome, SteamUserStatus,
};

#[cfg(all(test, not(target_os = "linux")))]
mod tests {
    use super::*;
    use oot_contracts::setup_progress::SetupProgress;
    use oot_contracts::ToolchainConsent;

    #[test]
    fn production_setup_stub_reports_unsupported_on_non_linux() {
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
