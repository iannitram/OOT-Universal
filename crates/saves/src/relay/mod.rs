//! Save-relay adapters: envelope codec, authored manifest, CLI subprocess adapter,
//! in-process upstream `save-relay` bridge, binary verification (`D12`/`D13`),
//! mobile HTTPS seam (`M17`/`M18`), retry backoff, and [`SelectedRelayBackend`].

pub mod cli;
pub mod embedded;
pub mod envelope;
pub mod manifest;
pub mod mobile;
pub mod provision;
pub mod retry;

use crate::local_backend::{LocalOnlyBackend, LocalOnlyError};
use crate::relay::cli::{RelayCliError, SaveRelayCli, DEFAULT_TIMEOUT};
use crate::relay::embedded::{EmbeddedRelayError, EmbeddedSaveRelayBackend};
use crate::relay::manifest::{provisional, Manifest};
use crate::relay::provision::{
    is_symlink_or_reparse, validate_absolute_no_traversal, verify_save_relay_binary,
    ProvisionError, SaveRelayBinarySpec,
};
use crate::session::{RelayBackend, RemoteState, TransferMode, TransferResult};
use crate::snapshot::BackupLimits;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_MANIFEST_FILE_BYTES: u64 = 64 * 1024;
const AUTO_MANIFEST_FILE_NAME: &str = ".oot-save-relay-manifest.json";

/// Configuration for selecting and verifying a live `save-relay` CLI backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayBackendConfig {
    /// Absolute path to the pinned `save-relay` binary.
    pub binary_path: PathBuf,
    /// Expected 64-character hexadecimal SHA-256 digest of `binary_path`.
    pub expected_sha256: String,
    /// Optional explicit path to a format-2 `save-relay` manifest JSON file.
    /// When `None`, the provisional launcher manifest is written beside `saves_dir`.
    pub manifest_path: Option<PathBuf>,
    /// Per-command timeout for `save-relay` subprocess invocations.
    pub timeout: Duration,
    /// Additional environment variables explicitly passed to the child process.
    pub extra_env: Vec<(OsString, OsString)>,
}

impl RelayBackendConfig {
    /// Creates a new [`RelayBackendConfig`] with [`DEFAULT_TIMEOUT`] and no explicit manifest path.
    pub fn new(binary_path: impl Into<PathBuf>, expected_sha256: impl Into<String>) -> Self {
        Self {
            binary_path: binary_path.into(),
            expected_sha256: expected_sha256.into(),
            manifest_path: None,
            timeout: DEFAULT_TIMEOUT,
            extra_env: Vec::new(),
        }
    }

    /// Sets an explicit format-2 manifest path.
    pub fn with_manifest_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.manifest_path = Some(path.into());
        self
    }

    /// Overrides the per-call subprocess timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Adds one extra environment variable forwarded to `save-relay`.
    pub fn with_env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.extra_env
            .push((key.as_ref().to_owned(), value.as_ref().to_owned()));
        self
    }
}

/// Unified error returned by [`SelectedRelayBackend`].
#[derive(Debug)]
pub enum SelectedRelayError {
    /// Error from the local-only offline backend.
    LocalOnly(LocalOnlyError),
    /// Error from the live `save-relay` CLI backend.
    Cli(RelayCliError),
    /// Error from the in-process embedded `save-relay` crate backend.
    Embedded(EmbeddedRelayError),
}

impl fmt::Display for SelectedRelayError {
    /// Formats a path-free relay backend error (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LocalOnly(err) => write!(f, "{err}"),
            Self::Cli(RelayCliError::Spawn(err)) => {
                write!(f, "could not start save-relay ({:?})", err.kind())
            }
            Self::Cli(RelayCliError::Process(err)) => {
                write!(f, "save-relay process error ({:?})", err.kind())
            }
            Self::Cli(err) => write!(f, "{err}"),
            Self::Embedded(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for SelectedRelayError {}

/// Runtime-selected [`RelayBackend`]: offline [`LocalOnlyBackend`], verified
/// [`SaveRelayCli`] subprocess, or in-process [`EmbeddedSaveRelayBackend`].
pub enum SelectedRelayBackend {
    LocalOnly(LocalOnlyBackend),
    Cli(Box<SaveRelayCli>),
    Embedded(Box<EmbeddedSaveRelayBackend>),
}

/// Alias for [`SelectedRelayBackend`].
pub type RelayBackendSelection = SelectedRelayBackend;

impl SelectedRelayBackend {
    /// Selects and constructs a [`RelayBackend`] for `saves_dir`.
    ///
    /// - When `config` is `None`, returns [`SelectedRelayBackend::LocalOnly`].
    /// - When `config` is `Some(cfg)`, verifies the binary via [`verify_save_relay_binary`],
    ///   loads or materializes the format-2 manifest, constructs [`SaveRelayCli`], and returns
    ///   [`SelectedRelayBackend::Cli`]. Fails closed on any invalid or tampered binary.
    pub fn from_config(
        config: Option<&RelayBackendConfig>,
        saves_dir: &Path,
        limits: BackupLimits,
    ) -> Result<Self, ProvisionError> {
        let Some(cfg) = config else {
            return Ok(Self::LocalOnly(LocalOnlyBackend::new(limits)));
        };

        let spec = SaveRelayBinarySpec::new(&cfg.binary_path, &cfg.expected_sha256);
        let verified = verify_save_relay_binary(&spec)?;
        validate_absolute_no_traversal(saves_dir)?;

        let (manifest_path, manifest) = match cfg.manifest_path.as_deref() {
            Some(explicit_path) => {
                let parsed = load_verified_manifest(explicit_path)?;
                (explicit_path.to_path_buf(), parsed)
            }
            None => {
                let manifest = provisional();
                let parent = saves_dir
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(saves_dir);
                let auto_path = parent.join(AUTO_MANIFEST_FILE_NAME);
                manifest.write_atomic(&auto_path)?;
                (auto_path, manifest)
            }
        };

        let mut cli = SaveRelayCli::new(verified.path(), &manifest_path, saves_dir, &manifest)?
            .with_timeout(cfg.timeout);
        for (key, value) in &cfg.extra_env {
            cli = cli.with_env(key, value);
        }
        Ok(Self::Cli(Box::new(cli)))
    }

    /// Wraps an in-process [`EmbeddedSaveRelayBackend`] inside [`SelectedRelayBackend`].
    pub fn from_embedded(backend: EmbeddedSaveRelayBackend) -> Self {
        Self::Embedded(Box::new(backend))
    }

    /// Returns `true` when this selection is backed by a verified `SaveRelayCli`.
    pub fn is_cli(&self) -> bool {
        matches!(self, Self::Cli(_))
    }

    /// Returns `true` when this selection is backed by the in-process `save-relay` crate.
    pub fn is_embedded(&self) -> bool {
        matches!(self, Self::Embedded(_))
    }

    /// Returns `true` when this selection is backed by `LocalOnlyBackend`.
    pub fn is_local_only(&self) -> bool {
        matches!(self, Self::LocalOnly(_))
    }
}

impl RelayBackend for SelectedRelayBackend {
    type Error = SelectedRelayError;

    fn observe_local(&mut self, save_dir: &Path) -> Result<Option<String>, Self::Error> {
        match self {
            Self::LocalOnly(backend) => backend
                .observe_local(save_dir)
                .map_err(SelectedRelayError::LocalOnly),
            Self::Cli(cli) => cli.observe_local(save_dir).map_err(SelectedRelayError::Cli),
            Self::Embedded(embedded) => embedded
                .observe_local(save_dir)
                .map_err(SelectedRelayError::Embedded),
        }
    }

    fn observe_remote(&mut self) -> Result<RemoteState, Self::Error> {
        match self {
            Self::LocalOnly(backend) => backend
                .observe_remote()
                .map_err(SelectedRelayError::LocalOnly),
            Self::Cli(cli) => cli.observe_remote().map_err(SelectedRelayError::Cli),
            Self::Embedded(embedded) => embedded
                .observe_remote()
                .map_err(SelectedRelayError::Embedded),
        }
    }

    fn pull(&mut self, save_dir: &Path, mode: TransferMode) -> Result<TransferResult, Self::Error> {
        match self {
            Self::LocalOnly(backend) => backend
                .pull(save_dir, mode)
                .map_err(SelectedRelayError::LocalOnly),
            Self::Cli(cli) => cli.pull(save_dir, mode).map_err(SelectedRelayError::Cli),
            Self::Embedded(embedded) => embedded
                .pull(save_dir, mode)
                .map_err(SelectedRelayError::Embedded),
        }
    }

    fn push(&mut self, save_dir: &Path, mode: TransferMode) -> Result<TransferResult, Self::Error> {
        match self {
            Self::LocalOnly(backend) => backend
                .push(save_dir, mode)
                .map_err(SelectedRelayError::LocalOnly),
            Self::Cli(cli) => cli.push(save_dir, mode).map_err(SelectedRelayError::Cli),
            Self::Embedded(embedded) => embedded
                .push(save_dir, mode)
                .map_err(SelectedRelayError::Embedded),
        }
    }
}

/// Reads and parses a caller-supplied format-2 manifest file without following symlinks or
/// exceeding [`MAX_MANIFEST_FILE_BYTES`].
fn load_verified_manifest(path: &Path) -> Result<Manifest, ProvisionError> {
    validate_absolute_no_traversal(path)?;
    let meta = fs::symlink_metadata(path).map_err(|e| ProvisionError::Io(e.kind()))?;
    if is_symlink_or_reparse(&meta) {
        return Err(ProvisionError::SymlinkOrReparsePoint);
    }
    if !meta.is_file() {
        return Err(ProvisionError::NotRegularFile);
    }
    if meta.len() > MAX_MANIFEST_FILE_BYTES {
        return Err(ProvisionError::TooLarge {
            actual: meta.len(),
            max: MAX_MANIFEST_FILE_BYTES,
        });
    }
    let file = File::open(path).map_err(|e| ProvisionError::Io(e.kind()))?;
    let mut bytes = Vec::with_capacity(meta.len().min(MAX_MANIFEST_FILE_BYTES) as usize);
    file.take(MAX_MANIFEST_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ProvisionError::Io(e.kind()))?;
    if bytes.len() as u64 > MAX_MANIFEST_FILE_BYTES {
        return Err(ProvisionError::TooLarge {
            actual: bytes.len() as u64,
            max: MAX_MANIFEST_FILE_BYTES,
        });
    }
    Ok(Manifest::parse(&bytes)?)
}
