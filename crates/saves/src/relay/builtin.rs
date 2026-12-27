// SPDX-License-Identifier: GPL-3.0-only
//! In-process `save-relay` account inspection, setup, loopback OAuth sign-in, and live backend
//! construction.
//!
//! Setup and loopback redirect handling are adapted from `iannitram/ACNH-Universal` (MIT License):
//! `crates/core/src/relay/setup.rs` and `crates/core/src/relay/loopback.rs`.
//! Copyright (c) 2026 ACNH-Universal contributors.

use save_relay::local::LocalStore;
use save_relay::platform::AppDirs;
use save_relay::service::Service;
use std::fmt;
use std::path::Path;

/// Environment variable that disables built-in `save-relay` auto-discovery when set to `"1"`.
pub const ENV_DISABLE_BUILTIN_RELAY: &str = "OOT_DISABLE_BUILTIN_RELAY";

/// Supported cloud save-sync providers for the built-in `save-relay` integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloudRelayProvider {
    GoogleDrive,
    Nextcloud,
    Dropbox,
}

impl CloudRelayProvider {
    /// Human-readable provider label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::GoogleDrive => "Google Drive",
            Self::Nextcloud => "Nextcloud",
            Self::Dropbox => "Dropbox",
        }
    }

    /// Stable lowercase configuration slug matching `save-relay`.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::GoogleDrive => "gdrive",
            Self::Nextcloud => "nextcloud",
            Self::Dropbox => "dropbox",
        }
    }

    /// Cycles to the next provider in UI display order.
    pub const fn next(self) -> Self {
        match self {
            Self::GoogleDrive => Self::Nextcloud,
            Self::Nextcloud => Self::Dropbox,
            Self::Dropbox => Self::GoogleDrive,
        }
    }

    /// Parses a provider slug (`"gdrive"`, `"nextcloud"`, `"dropbox"`).
    pub fn from_slug(s: &str) -> Option<Self> {
        match s {
            "gdrive" => Some(Self::GoogleDrive),
            "nextcloud" => Some(Self::Nextcloud),
            "dropbox" => Some(Self::Dropbox),
            _ => None,
        }
    }

    fn from_service(service: Service) -> Self {
        match service {
            Service::Gdrive => Self::GoogleDrive,
            Service::Nextcloud => Self::Nextcloud,
            Service::Dropbox => Self::Dropbox,
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn to_service(self) -> Service {
        match self {
            Self::GoogleDrive => Service::Gdrive,
            Self::Nextcloud => Service::Nextcloud,
            Self::Dropbox => Service::Dropbox,
        }
    }
}

/// Offline summary of an account configured in `save-relay`'s local `config.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltinRelayAccountSummary {
    pub provider: CloudRelayProvider,
    pub user: String,
    pub server: String,
    pub device: String,
}

impl BuiltinRelayAccountSummary {
    /// Human-readable service name (`"Google Drive"`, `"Nextcloud"`, `"Dropbox"`).
    pub fn service_label(&self) -> &'static str {
        self.provider.label()
    }

    /// Self-hosted server URL for [`CloudRelayProvider::Nextcloud`], or `None` for hosted OAuth.
    pub fn server_address(&self) -> Option<&str> {
        match self.provider {
            CloudRelayProvider::Nextcloud => Some(&self.server),
            CloudRelayProvider::GoogleDrive | CloudRelayProvider::Dropbox => None,
        }
    }
}

/// Path-free errors returned by the built-in `save-relay` manager (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuiltinRelayError {
    /// Save sync has not been configured.
    Unconfigured,
    /// `config.json` is present, but the credential is missing from the OS store.
    SignInMissing,
    /// The supplied server URL is invalid or does not use HTTPS.
    InvalidUrl,
    /// Credentials or provider selection are empty or invalid.
    InvalidCredentials,
    /// The interactive sign-in flow was cancelled or timed out.
    Cancelled,
    /// Neither loopback OAuth port (`53710`, `28710`) could be bound.
    PortBusy,
    /// Operation requires desktop `http` and `keyring` features unavailable on this target.
    UnsupportedOnTarget,
    /// Filesystem or socket I/O error (path-free summary).
    Io(String),
    /// Upstream `save-relay` error (path-free summary).
    Upstream(String),
}

impl fmt::Display for BuiltinRelayError {
    /// Formats a path-free diagnostic message (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unconfigured => f.write_str("save sync is not configured"),
            Self::SignInMissing => {
                f.write_str("save sync sign-in is missing from the credential store")
            }
            Self::InvalidUrl => f.write_str("server URL must be a valid https:// address"),
            Self::InvalidCredentials => f.write_str("account credentials are missing or invalid"),
            Self::Cancelled => f.write_str("save sync sign-in was cancelled or timed out"),
            Self::PortBusy => f.write_str("OAuth loopback ports 53710 and 28710 are in use"),
            Self::UnsupportedOnTarget => {
                f.write_str("built-in desktop save-relay is not supported on this target")
            }
            Self::Io(detail) => write!(f, "save sync I/O error: {detail}"),
            Self::Upstream(detail) => write!(f, "save sync error: {detail}"),
        }
    }
}

impl std::error::Error for BuiltinRelayError {}

/// Resolves `save-relay` config and data directories.
///
/// When both `config_home` and `data_home` are provided, returns `<config_home>/save-relay` and
/// `<data_home>/save-relay`. On desktop targets, missing overrides fall back to
/// `save_relay::platform::PathVars::current()`. On Android and iOS, omitting either override returns
/// [`BuiltinRelayError::UnsupportedOnTarget`].
pub fn resolve_builtin_app_dirs(
    config_home: Option<&Path>,
    data_home: Option<&Path>,
) -> Result<AppDirs, BuiltinRelayError> {
    if let (Some(config), Some(data)) = (config_home, data_home) {
        return Ok(AppDirs {
            config: config.join("save-relay"),
            data: data.join("save-relay"),
        });
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let vars = save_relay::platform::PathVars::current()
            .map_err(|err| BuiltinRelayError::Io(err.code().to_owned()))?;
        let config = config_home
            .map(|p| p.join("save-relay"))
            .unwrap_or_else(|| vars.config.join("save-relay"));
        let data = data_home
            .map(|p| p.join("save-relay"))
            .unwrap_or_else(|| vars.data.join("save-relay"));
        Ok(AppDirs { config, data })
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        Err(BuiltinRelayError::UnsupportedOnTarget)
    }
}

/// Inspects `config.json` in `app_dirs` without touching the network or credential store.
///
/// Returns `Ok(None)` when save sync has not been configured.
pub fn inspect_builtin_relay_account(
    app_dirs: &AppDirs,
) -> Result<Option<BuiltinRelayAccountSummary>, BuiltinRelayError> {
    let config = LocalStore::new(app_dirs.clone())
        .load_config()
        .map_err(|err| BuiltinRelayError::Upstream(err.code().to_owned()))?;
    let Some(config) = config else {
        return Ok(None);
    };
    let service = Service::from_server(&config.server)
        .map_err(|err| BuiltinRelayError::Upstream(err.code().to_owned()))?;
    Ok(Some(BuiltinRelayAccountSummary {
        provider: CloudRelayProvider::from_service(service),
        user: config.user,
        server: config.server,
        device: config.device,
    }))
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod desktop {
    use super::{
        inspect_builtin_relay_account, resolve_builtin_app_dirs, BuiltinRelayAccountSummary,
        BuiltinRelayError, CloudRelayProvider,
    };
    use crate::relay::embedded::{EmbeddedRelayConfig, EmbeddedSaveRelayBackend};
    use crate::relay::manifest::provisional;
    use save_relay::clients::{self, Client, ClientSet};
    use save_relay::creds::{self, CredentialStore, KeyringStore, Secret};
    use save_relay::http::UreqTransport;
    use save_relay::layout::{device_slug, Layout};
    use save_relay::local::{Config, LocalStore};
    use save_relay::oauth::{self, PlatformSignIn};
    use save_relay::platform::AppDirs;
    use save_relay::service::{self, Service};
    use std::io::{self, Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::path::Path;
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    const LOOPBACK_PORTS: [u16; 2] = [53710, 28710];
    const POLL_INTERVAL: Duration = Duration::from_millis(50);
    const READ_TIMEOUT: Duration = Duration::from_secs(5);
    const MAX_REQUEST_HEAD: u64 = 8192;
    const SUCCESS_HTML: &str = "<!doctype html><meta charset=\"utf-8\"><title>OOT Universal</title><p>Signed in. You can close this page and return to OOT Universal.</p>";

    /// Returns a sanitized device slug without logging the host machine name.
    fn machine_device_slug() -> String {
        let raw = std::env::var("COMPUTERNAME")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("HOSTNAME")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .unwrap_or_else(|| "desktop".to_owned());
        device_slug(&raw)
    }

    fn resolve_device_slug(device: Option<&str>) -> String {
        match device.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => device_slug(name),
            None => machine_device_slug(),
        }
    }

    fn map_save_relay_err(err: save_relay::Error) -> BuiltinRelayError {
        match err {
            save_relay::Error::NotSetUp => BuiltinRelayError::SignInMissing,
            save_relay::Error::AuthFailed => BuiltinRelayError::InvalidCredentials,
            save_relay::Error::Usage(msg) if msg.contains("not registered yet") => {
                BuiltinRelayError::Upstream(msg)
            }
            save_relay::Error::Usage(_) => BuiltinRelayError::InvalidCredentials,
            other => BuiltinRelayError::Upstream(other.code().to_owned()),
        }
    }

    fn validate_https_server_url(server_url: &str) -> Result<String, BuiltinRelayError> {
        let trimmed = server_url.trim();
        let has_https = trimmed
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"));
        if !has_https {
            return Err(BuiltinRelayError::InvalidUrl);
        }
        if trimmed
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\\' | '?' | '#' | '@'))
        {
            return Err(BuiltinRelayError::InvalidUrl);
        }
        let rest = &trimmed[8..];
        let authority = rest.split('/').next().unwrap_or_default();
        if authority.is_empty() || authority.starts_with(':') {
            return Err(BuiltinRelayError::InvalidUrl);
        }
        if authority.starts_with('[') {
            let Some(close) = authority.find(']') else {
                return Err(BuiltinRelayError::InvalidUrl);
            };
            if close <= 1 {
                return Err(BuiltinRelayError::InvalidUrl);
            }
            let tail = &authority[close + 1..];
            if !tail.is_empty() {
                let Some(port_str) = tail.strip_prefix(':') else {
                    return Err(BuiltinRelayError::InvalidUrl);
                };
                if port_str.is_empty()
                    || !port_str.bytes().all(|b| b.is_ascii_digit())
                    || port_str.parse::<u16>().ok().is_none_or(|p| p == 0)
                {
                    return Err(BuiltinRelayError::InvalidUrl);
                }
            }
        } else if let Some((host, port_str)) = authority.split_once(':') {
            if host.is_empty()
                || port_str.is_empty()
                || !port_str.bytes().all(|b| b.is_ascii_digit())
                || port_str.parse::<u16>().ok().is_none_or(|p| p == 0)
            {
                return Err(BuiltinRelayError::InvalidUrl);
            }
        }
        Ok(format!("https://{rest}"))
    }

    fn open_with_store(
        app_dirs: &AppDirs,
        saves_dir: &Path,
        creds: &dyn CredentialStore,
    ) -> Result<Option<EmbeddedSaveRelayBackend>, BuiltinRelayError> {
        let store = LocalStore::new(app_dirs.clone());
        let Some(config) = store.load_config().map_err(map_save_relay_err)? else {
            return Ok(None);
        };
        if config.format != save_relay::local::FORMAT {
            return Err(BuiltinRelayError::Upstream(format!(
                "unsupported config format {}",
                config.format
            )));
        }
        let service = Service::from_server(&config.server).map_err(map_save_relay_err)?;
        let transport: Arc<dyn save_relay::http::Transport> = Arc::new(UreqTransport::new());

        let remote: Box<dyn save_relay::remote::Remote> = if !service.uses_oauth() {
            let (cfg, password) =
                save_relay::cli::connection(&store, creds).map_err(map_save_relay_err)?;
            save_relay::cli::connect_with(&cfg.server, &cfg.user, password, transport)
                .map_err(map_save_relay_err)?
        } else {
            let clients = ClientSet::shipped();
            let client = platform_client(service, &clients);
            clients::registered(client, service.label()).map_err(map_save_relay_err)?;
            let opened =
                service::open_with(&config, creds, transport, save_relay::stamp::now, &clients)
                    .map_err(map_save_relay_err)?;
            opened.remote
        };

        let embedded = EmbeddedSaveRelayBackend::from_boxed(
            EmbeddedRelayConfig {
                remote_root: config.root,
                device: config.device,
                app_dirs: app_dirs.clone(),
                manifest: provisional(),
                saves_dir: saves_dir.to_path_buf(),
            },
            remote,
        )
        .map_err(|err| BuiltinRelayError::Upstream(err.to_string()))?;

        Ok(Some(embedded))
    }

    fn platform_client(service: Service, clients: &ClientSet) -> Client {
        match service {
            Service::Gdrive => clients.google_desktop,
            Service::Dropbox => clients.dropbox,
            Service::Nextcloud => clients.dropbox,
        }
    }

    /// Opens the built-in `save-relay` backend at `app_dirs` using the OS keyring and `ureq`.
    ///
    /// Returns `Ok(None)` only when `config.json` is absent. When `config.json` exists but
    /// credentials are missing, returns `Err(BuiltinRelayError::SignInMissing)` so saves never
    /// silently diverge.
    pub fn open_builtin_relay_backend_at(
        app_dirs: &AppDirs,
        saves_dir: &Path,
    ) -> Result<Option<EmbeddedSaveRelayBackend>, BuiltinRelayError> {
        let creds = KeyringStore::new();
        open_with_store(app_dirs, saves_dir, &creds)
    }

    /// Opens the built-in `save-relay` backend using the platform default `save-relay` folders.
    pub fn open_builtin_relay_backend(
        saves_dir: &Path,
    ) -> Result<Option<EmbeddedSaveRelayBackend>, BuiltinRelayError> {
        let app_dirs = resolve_builtin_app_dirs(None, None)?;
        open_builtin_relay_backend_at(&app_dirs, saves_dir)
    }

    /// Validates, verifies, and persists a Nextcloud WebDAV account at `app_dirs`.
    ///
    /// Requires an `https://` server URL. The app password is written exclusively to the OS
    /// credential store and never written to `config.json` or errors.
    pub fn setup_builtin_nextcloud_at(
        app_dirs: &AppDirs,
        server_url: &str,
        username: &str,
        app_password: &str,
        device: Option<&str>,
    ) -> Result<BuiltinRelayAccountSummary, BuiltinRelayError> {
        let server = validate_https_server_url(server_url)?;
        let user = username.trim();
        if user.is_empty() || app_password.is_empty() {
            return Err(BuiltinRelayError::InvalidCredentials);
        }

        let password = Secret::new(app_password);
        let account = creds::account(&server, user).map_err(map_save_relay_err)?;
        let layout = Layout::new(save_relay::cli::DEFAULT_ROOT).map_err(map_save_relay_err)?;
        let device = resolve_device_slug(device);
        let transport: Arc<dyn save_relay::http::Transport> = Arc::new(UreqTransport::new());
        let remote = save_relay::cli::connect_with(&server, user, password.clone(), transport)
            .map_err(map_save_relay_err)?;
        remote.list("").map_err(map_save_relay_err)?;
        save_relay::remote::ensure_dir(&*remote, layout.root()).map_err(map_save_relay_err)?;

        let creds = KeyringStore::new();
        let store = LocalStore::new(app_dirs.clone());
        if let Some(old) = store.load_config().map_err(map_save_relay_err)? {
            if old.server != server || old.user != user {
                if let Ok(stale_accounts) = service::credential_accounts(&old) {
                    for stale in stale_accounts {
                        let _ = creds.delete(&stale);
                    }
                }
            }
        }
        creds.set(&account, &password).map_err(map_save_relay_err)?;
        let config = Config {
            format: save_relay::local::FORMAT,
            server: server.clone(),
            user: user.to_owned(),
            root: layout.root().to_owned(),
            device: device.clone(),
        };
        store.save_config(&config).map_err(map_save_relay_err)?;

        Ok(BuiltinRelayAccountSummary {
            provider: CloudRelayProvider::Nextcloud,
            user: user.to_owned(),
            server,
            device,
        })
    }

    /// Convenience wrapper over [`setup_builtin_nextcloud_at`] using default desktop folders.
    pub fn setup_builtin_nextcloud(
        server_url: &str,
        username: &str,
        app_password: &str,
        device: Option<&str>,
    ) -> Result<BuiltinRelayAccountSummary, BuiltinRelayError> {
        let app_dirs = resolve_builtin_app_dirs(None, None)?;
        setup_builtin_nextcloud_at(&app_dirs, server_url, username, app_password, device)
    }

    /// Active loopback OAuth sign-in awaiting the browser redirect.
    pub struct PendingBuiltinOauth {
        provider: CloudRelayProvider,
        service: Service,
        client: Client,
        app_dirs: AppDirs,
        listener: TcpListener,
        port: u16,
        sign_in: PlatformSignIn,
        device: String,
        root: String,
    }

    impl PendingBuiltinOauth {
        /// Returns the provider authorization URL to open in the user's browser.
        pub fn auth_url(&self) -> &str {
            &self.sign_in.url
        }

        /// Returns the loopback port bound on `127.0.0.1` (`53710` or fallback `28710`).
        pub fn port(&self) -> u16 {
            self.port
        }
    }

    fn bind_loopback() -> Result<(TcpListener, u16), BuiltinRelayError> {
        for &port in &LOOPBACK_PORTS {
            if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) {
                listener
                    .set_nonblocking(true)
                    .map_err(|err| BuiltinRelayError::Io(format!("{:?}", err.kind())))?;
                let bound = listener
                    .local_addr()
                    .map_err(|err| BuiltinRelayError::Io(format!("{:?}", err.kind())))?
                    .port();
                return Ok((listener, bound));
            }
        }
        Err(BuiltinRelayError::PortBusy)
    }

    /// Starts a desktop browser OAuth sign-in for Google Drive or Dropbox, binding `127.0.0.1`
    /// on port `53710` (falling back to `28710`).
    pub fn start_builtin_oauth_signin(
        provider: CloudRelayProvider,
        app_dirs: &AppDirs,
        device: Option<&str>,
    ) -> Result<PendingBuiltinOauth, BuiltinRelayError> {
        let service = provider.to_service();
        if !service.uses_oauth() {
            return Err(BuiltinRelayError::InvalidCredentials);
        }
        let oauth_provider = oauth::provider(service)
            .ok_or_else(|| BuiltinRelayError::Upstream("OAuth provider unavailable".to_owned()))?;
        let clients = ClientSet::shipped();
        let client = platform_client(service, &clients);
        clients::registered(client, service.label()).map_err(map_save_relay_err)?;

        let (listener, port) = bind_loopback()?;
        let redirect_uri = format!("http://127.0.0.1:{port}/");
        let sign_in = oauth::start_platform_sign_in(
            oauth_provider,
            client,
            &redirect_uri,
            save_relay::stamp::now(),
        )
        .map_err(map_save_relay_err)?;

        let existing = inspect_builtin_relay_account(app_dirs)?;
        let device = match device.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => device_slug(name),
            None => existing
                .as_ref()
                .map(|summary| summary.device.clone())
                .unwrap_or_else(machine_device_slug),
        };
        let root = LocalStore::new(app_dirs.clone())
            .load_config()
            .map_err(map_save_relay_err)?
            .map(|cfg| cfg.root)
            .unwrap_or_else(|| save_relay::cli::DEFAULT_ROOT.to_owned());

        Ok(PendingBuiltinOauth {
            provider,
            service,
            client,
            app_dirs: app_dirs.clone(),
            listener,
            port,
            sign_in,
            device,
            root,
        })
    }

    /// Waits for the loopback OAuth redirect up to `timeout`, exchanges the authorization code,
    /// stores the refresh token in the OS keyring, and persists `config.json`.
    pub fn finish_builtin_oauth_signin(
        pending: PendingBuiltinOauth,
        timeout: Duration,
    ) -> Result<BuiltinRelayAccountSummary, BuiltinRelayError> {
        let target = wait_for_redirect(&pending.listener, timeout)?;
        let redirect_url = format!("http://127.0.0.1:{}{target}", pending.port);
        let oauth_provider = oauth::provider(pending.service)
            .ok_or_else(|| BuiltinRelayError::Upstream("OAuth provider unavailable".to_owned()))?;
        let transport: Arc<dyn save_relay::http::Transport> = Arc::new(UreqTransport::new());
        let tokens = oauth::finish_platform_sign_in(
            oauth_provider,
            pending.client,
            &pending.sign_in,
            &redirect_url,
            &*transport,
            save_relay::stamp::now,
        )
        .map_err(map_save_relay_err)?;

        let creds = KeyringStore::new();
        let store = LocalStore::new(pending.app_dirs);
        let user = save_relay::cli::finish_platform_setup(
            pending.service,
            tokens,
            pending.client,
            "desktop",
            Some(&pending.device),
            &pending.root,
            &creds,
            &store,
            transport,
            save_relay::stamp::now,
        )
        .map_err(map_save_relay_err)?;

        Ok(BuiltinRelayAccountSummary {
            provider: pending.provider,
            user,
            server: pending.service.key().to_owned(),
            device: pending.device,
        })
    }

    /// Signs out of the built-in `save-relay` account at `app_dirs` by deleting stored
    /// credentials from the OS keyring and removing `config.json`.
    pub fn sign_out_builtin_relay_at(app_dirs: &AppDirs) -> Result<(), BuiltinRelayError> {
        let store = LocalStore::new(app_dirs.clone());
        let creds = KeyringStore::new();
        let mut first_err: Option<BuiltinRelayError> = None;

        match store.load_config() {
            Ok(Some(config)) => match service::credential_accounts(&config) {
                Ok(accounts) => {
                    for account in accounts {
                        if let Err(err) = creds.delete(&account) {
                            first_err.get_or_insert_with(|| map_save_relay_err(err));
                        }
                    }
                }
                Err(err) => {
                    first_err.get_or_insert_with(|| map_save_relay_err(err));
                }
            },
            Ok(None) => {}
            Err(err) => {
                first_err.get_or_insert_with(|| map_save_relay_err(err));
            }
        }
        if let Err(err) = store.clear_config() {
            first_err.get_or_insert_with(|| map_save_relay_err(err));
        }

        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Convenience wrapper over [`sign_out_builtin_relay_at`] using default desktop folders.
    pub fn sign_out_builtin_relay() -> Result<(), BuiltinRelayError> {
        let app_dirs = resolve_builtin_app_dirs(None, None)?;
        sign_out_builtin_relay_at(&app_dirs)
    }

    fn wait_for_redirect(
        listener: &TcpListener,
        timeout: Duration,
    ) -> Result<String, BuiltinRelayError> {
        let started = Instant::now();
        loop {
            if started.elapsed() >= timeout {
                return Err(BuiltinRelayError::Cancelled);
            }
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    match read_request_head(&mut stream) {
                        RequestHead::Line(line) => {
                            let target = line.split_whitespace().nth(1).unwrap_or("");
                            let is_redirect = target.split(['?', '#']).next() == Some("/")
                                && (target.contains("code=") || target.contains("error="));
                            if is_redirect {
                                let _ = write!(
                                    stream,
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    SUCCESS_HTML.len(),
                                    SUCCESS_HTML
                                );
                                let _ = stream.flush();
                                return Ok(target.to_owned());
                            }
                            let _ = stream.write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                            let _ = stream.flush();
                        }
                        RequestHead::TooLarge => reject_oversized_head(&mut stream),
                        RequestHead::Incomplete => {}
                    }
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                            | io::ErrorKind::ConnectionAborted
                    ) =>
                {
                    thread::sleep(POLL_INTERVAL);
                }
                Err(err) => return Err(BuiltinRelayError::Io(format!("{:?}", err.kind()))),
            }
        }
    }

    enum RequestHead {
        Line(String),
        TooLarge,
        Incomplete,
    }

    fn read_request_head(stream: &mut TcpStream) -> RequestHead {
        let deadline = Instant::now() + READ_TIMEOUT;
        let mut data = Vec::new();
        let mut chunk = [0_u8; 1024];
        while (data.len() as u64) < MAX_REQUEST_HEAD && head_end(&data).is_none() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if stream
                .set_read_timeout(Some(left.max(Duration::from_millis(1))))
                .is_err()
            {
                break;
            }
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => data.extend_from_slice(&chunk[..n]),
            }
        }
        match head_end(&data) {
            Some(end) if (end as u64) <= MAX_REQUEST_HEAD => {
                let Some(line_end) = data.iter().position(|&b| b == b'\n') else {
                    return RequestHead::Incomplete;
                };
                RequestHead::Line(String::from_utf8_lossy(&data[..line_end]).into_owned())
            }
            Some(_) => RequestHead::TooLarge,
            None if (data.len() as u64) >= MAX_REQUEST_HEAD => RequestHead::TooLarge,
            None => RequestHead::Incomplete,
        }
    }

    fn reject_oversized_head(stream: &mut TcpStream) {
        let _ = stream.write_all(
            b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        let _ = stream.flush();
        let _ = stream.shutdown(Shutdown::Write);
    }

    fn head_end(data: &[u8]) -> Option<usize> {
        let crlf = data
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|i| i + 4);
        let lf = data.windows(2).position(|w| w == b"\n\n").map(|i| i + 2);
        match (crlf, lf) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use save_relay::creds::MemoryStore;
        use std::sync::atomic::{AtomicUsize, Ordering};

        static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

        struct TempDirs {
            root: std::path::PathBuf,
            app_dirs: AppDirs,
            saves: std::path::PathBuf,
        }

        impl TempDirs {
            fn new(label: &str) -> Self {
                #[cfg(unix)]
                let base = std::fs::canonicalize(std::env::temp_dir())
                    .unwrap_or_else(|_| std::env::temp_dir());
                #[cfg(not(unix))]
                let base = std::env::temp_dir();
                let root = base.join(format!(
                    "oot-builtin-unit-{label}-{}-{}",
                    std::process::id(),
                    NEXT_DIR.fetch_add(1, Ordering::Relaxed)
                ));
                let _ = std::fs::remove_dir_all(&root);
                let config = root.join("config");
                let data = root.join("data");
                let saves = root.join("saves");
                std::fs::create_dir_all(&config).unwrap();
                std::fs::create_dir_all(&data).unwrap();
                std::fs::create_dir_all(&saves).unwrap();
                Self {
                    root,
                    app_dirs: AppDirs { config, data },
                    saves,
                }
            }
        }

        impl Drop for TempDirs {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }

        #[test]
        fn open_with_store_returns_sign_in_missing_when_config_exists_without_secret() {
            let dirs = TempDirs::new("missing-secret");
            let store = LocalStore::new(dirs.app_dirs.clone());
            store
                .save_config(&Config {
                    format: save_relay::local::FORMAT,
                    server: "https://cloud.example.invalid".to_owned(),
                    user: "player".to_owned(),
                    root: save_relay::cli::DEFAULT_ROOT.to_owned(),
                    device: "test-pc".to_owned(),
                })
                .unwrap();

            let err = match open_with_store(&dirs.app_dirs, &dirs.saves, &MemoryStore::new()) {
                Ok(_) => panic!("expected SignInMissing"),
                Err(err) => err,
            };
            assert_eq!(err, BuiltinRelayError::SignInMissing);
        }

        #[test]
        fn validate_https_server_url_rejects_http_and_empty_host() {
            assert_eq!(
                validate_https_server_url("http://cloud.example.invalid"),
                Err(BuiltinRelayError::InvalidUrl)
            );
            assert_eq!(
                validate_https_server_url("https://"),
                Err(BuiltinRelayError::InvalidUrl)
            );
            assert_eq!(
                validate_https_server_url("https://cloud.example.invalid"),
                Ok("https://cloud.example.invalid".to_owned())
            );
        }

        #[test]
        fn validate_https_server_url_normalizes_scheme_and_rejects_unsafe_components() {
            for (input, expected) in [
                (
                    "  HTTPS://Cloud.Example.Invalid/nc  ",
                    "https://Cloud.Example.Invalid/nc",
                ),
                (
                    "https://cloud.example.invalid:8443/nc",
                    "https://cloud.example.invalid:8443/nc",
                ),
                (
                    "https://cloud.example.invalid:8443/nextcloud/",
                    "https://cloud.example.invalid:8443/nextcloud/",
                ),
                ("https://[::1]:8443/nc", "https://[::1]:8443/nc"),
            ] {
                let validated = validate_https_server_url(input).unwrap();
                assert_eq!(validated, expected);
                assert!(
                    save_relay::creds::account(&validated, "player")
                        .is_ok_and(|acct| !acct.is_empty()),
                    "save_relay::creds::account rejected {validated:?}"
                );
            }
            for rejected in [
                "https://user:secret@cloud.example.invalid",
                "https://:8443",
                "https://cloud.example.invalid:0",
                "https://cloud.example.invalid:99999",
                "https://cloud.example.invalid?x=1",
                "https://cloud.example.invalid#frag",
                "https://cloud.example.invalid\\foo",
                "https://cloud.example.invalid\n/nc",
                "https://cloud.example.invalid/a b",
                "https://[]/nc",
                "https://[::1",
                "https://[::1]:0",
                "https://[::1]:99999",
            ] {
                assert_eq!(
                    validate_https_server_url(rejected),
                    Err(BuiltinRelayError::InvalidUrl),
                    "expected InvalidUrl for {rejected:?}"
                );
            }
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use desktop::{
    finish_builtin_oauth_signin, open_builtin_relay_backend, open_builtin_relay_backend_at,
    setup_builtin_nextcloud, setup_builtin_nextcloud_at, sign_out_builtin_relay,
    sign_out_builtin_relay_at, start_builtin_oauth_signin, PendingBuiltinOauth,
};

#[cfg(any(target_os = "android", target_os = "ios"))]
/// Mobile (Android/iOS) stub returning [`BuiltinRelayError::UnsupportedOnTarget`].
pub fn open_builtin_relay_backend(
    _saves_dir: &Path,
) -> Result<Option<crate::relay::embedded::EmbeddedSaveRelayBackend>, BuiltinRelayError> {
    Err(BuiltinRelayError::UnsupportedOnTarget)
}

#[cfg(any(target_os = "android", target_os = "ios"))]
/// Mobile (Android/iOS) stub returning [`BuiltinRelayError::UnsupportedOnTarget`].
pub fn open_builtin_relay_backend_at(
    _app_dirs: &AppDirs,
    _saves_dir: &Path,
) -> Result<Option<crate::relay::embedded::EmbeddedSaveRelayBackend>, BuiltinRelayError> {
    Err(BuiltinRelayError::UnsupportedOnTarget)
}

#[cfg(any(target_os = "android", target_os = "ios"))]
/// Mobile (Android/iOS) stub returning [`BuiltinRelayError::UnsupportedOnTarget`].
pub fn setup_builtin_nextcloud_at(
    _app_dirs: &AppDirs,
    _server_url: &str,
    _username: &str,
    _app_password: &str,
    _device: Option<&str>,
) -> Result<BuiltinRelayAccountSummary, BuiltinRelayError> {
    Err(BuiltinRelayError::UnsupportedOnTarget)
}

#[cfg(any(target_os = "android", target_os = "ios"))]
/// Mobile (Android/iOS) stub returning [`BuiltinRelayError::UnsupportedOnTarget`].
pub fn setup_builtin_nextcloud(
    _server_url: &str,
    _username: &str,
    _app_password: &str,
    _device: Option<&str>,
) -> Result<BuiltinRelayAccountSummary, BuiltinRelayError> {
    Err(BuiltinRelayError::UnsupportedOnTarget)
}

#[cfg(any(target_os = "android", target_os = "ios"))]
/// Mobile (Android/iOS) stub returning [`BuiltinRelayError::UnsupportedOnTarget`].
pub fn sign_out_builtin_relay_at(_app_dirs: &AppDirs) -> Result<(), BuiltinRelayError> {
    Err(BuiltinRelayError::UnsupportedOnTarget)
}

#[cfg(any(target_os = "android", target_os = "ios"))]
/// Mobile (Android/iOS) stub returning [`BuiltinRelayError::UnsupportedOnTarget`].
pub fn sign_out_builtin_relay() -> Result<(), BuiltinRelayError> {
    Err(BuiltinRelayError::UnsupportedOnTarget)
}
