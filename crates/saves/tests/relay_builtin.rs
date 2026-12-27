// SPDX-License-Identifier: GPL-3.0-only
//! Hermetic tests for the built-in `save-relay` account manager (`crates/saves/src/relay/builtin.rs`).
//!
//! Uses isolated temporary directories only; never reads or writes host app directories or
//! OS keyring entries.

use oot_saves::relay::builtin::{
    inspect_builtin_relay_account, resolve_builtin_app_dirs, BuiltinRelayAccountSummary,
    BuiltinRelayError, CloudRelayProvider,
};
use oot_saves::{BackupLimits, ProvisionError, SelectedRelayBackend};
use save_relay::local::{Config, LocalStore};
use save_relay::platform::AppDirs;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct ScratchDirs {
    root: PathBuf,
    config_home: PathBuf,
    data_home: PathBuf,
    saves_dir: PathBuf,
}

impl ScratchDirs {
    fn new(label: &str) -> Self {
        #[cfg(unix)]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        #[cfg(not(unix))]
        let base = std::env::temp_dir();
        let root = base.join(format!(
            "oot-relay-builtin-test-{label}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let config_home = root.join("config-home");
        let data_home = root.join("data-home");
        let saves_dir = root.join("saves");
        fs::create_dir_all(&config_home).unwrap();
        fs::create_dir_all(&data_home).unwrap();
        fs::create_dir_all(&saves_dir).unwrap();
        Self {
            root,
            config_home,
            data_home,
            saves_dir,
        }
    }

    fn app_dirs(&self) -> AppDirs {
        resolve_builtin_app_dirs(Some(&self.config_home), Some(&self.data_home)).unwrap()
    }
}

impl Drop for ScratchDirs {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn cloud_relay_provider_labels_slugs_and_cycle() {
    let cases = [
        (CloudRelayProvider::GoogleDrive, "Google Drive", "gdrive"),
        (CloudRelayProvider::Nextcloud, "Nextcloud", "nextcloud"),
        (CloudRelayProvider::Dropbox, "Dropbox", "dropbox"),
    ];
    for (provider, label, slug) in cases {
        assert_eq!(provider.label(), label);
        assert_eq!(provider.slug(), slug);
        assert_eq!(CloudRelayProvider::from_slug(slug), Some(provider));
    }
    assert_eq!(CloudRelayProvider::from_slug("unknown"), None);
    assert_eq!(
        CloudRelayProvider::GoogleDrive.next(),
        CloudRelayProvider::Nextcloud
    );
    assert_eq!(
        CloudRelayProvider::Nextcloud.next(),
        CloudRelayProvider::Dropbox
    );
    assert_eq!(
        CloudRelayProvider::Dropbox.next(),
        CloudRelayProvider::GoogleDrive
    );
}

#[test]
fn account_summary_server_address_only_for_nextcloud() {
    let nextcloud = BuiltinRelayAccountSummary {
        provider: CloudRelayProvider::Nextcloud,
        user: "player".to_owned(),
        server: "https://cloud.example.invalid".to_owned(),
        device: "desktop".to_owned(),
    };
    assert_eq!(nextcloud.service_label(), "Nextcloud");
    assert_eq!(
        nextcloud.server_address(),
        Some("https://cloud.example.invalid")
    );

    let dropbox = BuiltinRelayAccountSummary {
        provider: CloudRelayProvider::Dropbox,
        user: concat!("player", "@", "example.invalid").to_owned(),
        server: "dropbox".to_owned(),
        device: "desktop".to_owned(),
    };
    assert_eq!(dropbox.service_label(), "Dropbox");
    assert_eq!(dropbox.server_address(), None);
}

#[test]
fn resolve_builtin_app_dirs_appends_save_relay_subdir() {
    let scratch = ScratchDirs::new("resolve");
    let dirs = scratch.app_dirs();
    assert_eq!(dirs.config, scratch.config_home.join("save-relay"));
    assert_eq!(dirs.data, scratch.data_home.join("save-relay"));
}

#[test]
fn inspect_returns_none_when_unconfigured() {
    let scratch = ScratchDirs::new("unconfigured");
    let dirs = scratch.app_dirs();
    assert_eq!(inspect_builtin_relay_account(&dirs).unwrap(), None);
}

#[test]
fn inspect_reads_nextcloud_config_offline_without_keyring() {
    let scratch = ScratchDirs::new("inspect-nc");
    let dirs = scratch.app_dirs();
    LocalStore::new(dirs.clone())
        .save_config(&Config {
            format: save_relay::local::FORMAT,
            server: "https://cloud.example.invalid".to_owned(),
            user: "player".to_owned(),
            root: save_relay::cli::DEFAULT_ROOT.to_owned(),
            device: "test-device".to_owned(),
        })
        .unwrap();

    let summary = inspect_builtin_relay_account(&dirs)
        .unwrap()
        .expect("configured account should be returned");
    assert_eq!(summary.provider, CloudRelayProvider::Nextcloud);
    assert_eq!(summary.user, "player");
    assert_eq!(summary.server, "https://cloud.example.invalid");
    assert_eq!(summary.device, "test-device");
}

#[test]
fn from_config_or_builtin_returns_local_only_when_unconfigured_or_none() {
    let scratch = ScratchDirs::new("local-only");
    let dirs = scratch.app_dirs();

    let none_dirs = SelectedRelayBackend::from_config_or_builtin(
        None,
        None,
        &scratch.saves_dir,
        BackupLimits::default(),
    )
    .unwrap();
    assert!(none_dirs.is_local_only());

    let empty_dirs = SelectedRelayBackend::from_config_or_builtin(
        None,
        Some(&dirs),
        &scratch.saves_dir,
        BackupLimits::default(),
    )
    .unwrap();
    assert!(empty_dirs.is_local_only());
}

#[test]
fn from_config_or_builtin_fails_closed_when_config_exists_without_credentials() {
    let scratch = ScratchDirs::new("fail-closed");
    let dirs = scratch.app_dirs();
    let fake_user = format!("oot-hermetic-{}", std::process::id());
    LocalStore::new(dirs.clone())
        .save_config(&Config {
            format: save_relay::local::FORMAT,
            server: "https://invalid.example.invalid".to_owned(),
            user: fake_user,
            root: save_relay::cli::DEFAULT_ROOT.to_owned(),
            device: "test-device".to_owned(),
        })
        .unwrap();

    let err = match SelectedRelayBackend::from_config_or_builtin(
        None,
        Some(&dirs),
        &scratch.saves_dir,
        BackupLimits::default(),
    ) {
        Ok(_) => panic!("must fail closed when config.json exists without credentials"),
        Err(err) => err,
    };
    assert!(
        matches!(
            err,
            ProvisionError::Builtin(BuiltinRelayError::SignInMissing)
                | ProvisionError::Builtin(BuiltinRelayError::Upstream(_))
        ),
        "unexpected error: {err}"
    );
    let rendered = err.to_string();
    assert!(
        !rendered.contains(&scratch.root.to_string_lossy().to_string()),
        "error leaked host path: {rendered}"
    );
}
