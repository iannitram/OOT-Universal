//! Save-relay adapters: envelope codec, authored manifest, CLI subprocess adapter,
//! in-process upstream `save-relay` bridge, binary verification (`D12`/`D13`),
//! mobile HTTPS seam (`M18`), retry backoff, and [`SelectedRelayBackend`].

pub mod builtin;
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
    is_symlink_or_reparse, normalize_sha256_hex, validate_absolute_no_traversal,
    verify_save_relay_binary, ProvisionError, SaveRelayBinarySpec,
};
use crate::session::{RelayBackend, RemoteState, TransferMode, TransferResult};
use crate::snapshot::BackupLimits;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_MANIFEST_FILE_BYTES: u64 = 64 * 1024;
const MAX_SIDECAR_BYTES: u64 = 4096;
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

    /// Selects a [`RelayBackend`] from an explicit CLI configuration or an optional built-in
    /// `save-relay` account directory.
    ///
    /// - When `config` is `Some(_)`, delegates to [`Self::from_config`] (`Cli`).
    /// - Else when `OOT_DISABLE_BUILTIN_RELAY=1`, returns [`Self::LocalOnly`].
    /// - Else when `app_dirs` is `Some(dirs)`, opens the built-in account via
    ///   [`builtin::open_builtin_relay_backend_at`]: `Ok(Some(e))` -> `Embedded`,
    ///   `Ok(None)` -> `LocalOnly`, `Err(e)` -> `Err(ProvisionError::Builtin(e))` (fails closed).
    /// - Else (`app_dirs` is `None`) returns [`Self::LocalOnly`] so callers explicitly opt in to
    ///   ambient host account directories.
    pub fn from_config_or_builtin(
        config: Option<&RelayBackendConfig>,
        app_dirs: Option<&save_relay::platform::AppDirs>,
        saves_dir: &Path,
        limits: BackupLimits,
    ) -> Result<Self, ProvisionError> {
        if config.is_some() {
            return Self::from_config(config, saves_dir, limits);
        }
        if std::env::var_os("OOT_DISABLE_BUILTIN_RELAY").is_some_and(|v| v == "1") {
            return Ok(Self::LocalOnly(LocalOnlyBackend::new(limits)));
        }
        let Some(dirs) = app_dirs else {
            return Ok(Self::LocalOnly(LocalOnlyBackend::new(limits)));
        };
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            match builtin::open_builtin_relay_backend_at(dirs, saves_dir)? {
                Some(embedded) => Ok(Self::from_embedded(embedded)),
                None => Ok(Self::LocalOnly(LocalOnlyBackend::new(limits))),
            }
        }
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            let _ = dirs;
            Ok(Self::LocalOnly(LocalOnlyBackend::new(limits)))
        }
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

/// Discovers and verifies a bundled sibling `save-relay` binary relative to `launcher_exe`.
///
/// - When no bundled binary is present (`ErrorKind::NotFound`), returns `Ok(None)` so the
///   launcher cleanly falls back to [`LocalOnlyBackend`].
/// - On Windows (or when `launcher_exe` has an ASCII-case-insensitive `.exe` extension),
///   probes `save-relay.exe` and `save-relay.exe.sha256` beside `launcher_exe`.
/// - On Unix, probes `save-relay` and `save-relay.sha256` beside `launcher_exe`; when
///   `launcher_exe` lives in a macOS `.app` bundle's `Contents/MacOS/` directory and the
///   sibling sidecar is absent, falls back to `Contents/Resources/save-relay.sha256`.
/// - Fails closed with a path-free [`ProvisionError`] (`M10`) if the binary or sidecar is
///   a symlink/reparse point, not a regular file, missing its sidecar, contains an invalid
///   digest, or fails [`verify_save_relay_binary`].
pub fn discover_bundled_save_relay(
    launcher_exe: &Path,
) -> Result<Option<RelayBackendConfig>, ProvisionError> {
    let Some(exe_dir) = launcher_exe
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
    else {
        return Ok(None);
    };
    validate_absolute_no_traversal(exe_dir)?;

    let has_exe_ext = launcher_exe
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    let (bin_name, candidate_bin, meta) = if has_exe_ext {
        let name = "save-relay.exe";
        let candidate = exe_dir.join(name);
        match fs::symlink_metadata(&candidate) {
            Ok(meta) => (name, candidate, meta),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(ProvisionError::Io(err.kind())),
        }
    } else {
        let name = "save-relay";
        let candidate = exe_dir.join(name);
        match fs::symlink_metadata(&candidate) {
            Ok(meta) => (name, candidate, meta),
            Err(err) if err.kind() == io::ErrorKind::NotFound && cfg!(windows) => {
                let win_name = "save-relay.exe";
                let win_candidate = exe_dir.join(win_name);
                match fs::symlink_metadata(&win_candidate) {
                    Ok(meta) => (win_name, win_candidate, meta),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(e) => return Err(ProvisionError::Io(e.kind())),
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(ProvisionError::Io(err.kind())),
        }
    };
    if is_symlink_or_reparse(&meta) {
        return Err(ProvisionError::SymlinkOrReparsePoint);
    }
    if !meta.is_file() {
        return Err(ProvisionError::NotRegularFile);
    }

    let sibling_sidecar = exe_dir.join(format!("{bin_name}.sha256"));
    let digest = match read_verified_sidecar_digest(&sibling_sidecar) {
        Ok(digest) => digest,
        Err(ProvisionError::Io(io::ErrorKind::NotFound))
            if exe_dir.file_name() == Some(OsStr::new("MacOS")) =>
        {
            let Some(contents_dir) = exe_dir.parent() else {
                return Err(ProvisionError::Io(io::ErrorKind::NotFound));
            };
            let resources_sidecar = contents_dir.join("Resources").join("save-relay.sha256");
            read_verified_sidecar_digest(&resources_sidecar)?
        }
        Err(err) => return Err(err),
    };

    let spec = SaveRelayBinarySpec::new(&candidate_bin, &digest);
    let verified = verify_save_relay_binary(&spec)?;
    Ok(Some(RelayBackendConfig::new(
        verified.path(),
        verified.sha256_hex(),
    )))
}

/// Reads a bounded `.sha256` sidecar file (rejecting symlinks/reparse points and non-regular
/// files) and validates its first whitespace-delimited token as a 64-char ASCII hex SHA-256 digest.
fn read_verified_sidecar_digest(sidecar_path: &Path) -> Result<String, ProvisionError> {
    validate_absolute_no_traversal(sidecar_path)?;
    let meta = fs::symlink_metadata(sidecar_path).map_err(|e| ProvisionError::Io(e.kind()))?;
    if is_symlink_or_reparse(&meta) {
        return Err(ProvisionError::SymlinkOrReparsePoint);
    }
    if !meta.is_file() {
        return Err(ProvisionError::NotRegularFile);
    }
    if meta.len() > MAX_SIDECAR_BYTES {
        return Err(ProvisionError::TooLarge {
            actual: meta.len(),
            max: MAX_SIDECAR_BYTES,
        });
    }
    let file = File::open(sidecar_path).map_err(|e| ProvisionError::Io(e.kind()))?;
    let mut bytes = Vec::with_capacity(meta.len().min(MAX_SIDECAR_BYTES) as usize);
    file.take(MAX_SIDECAR_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ProvisionError::Io(e.kind()))?;
    if bytes.len() as u64 > MAX_SIDECAR_BYTES {
        return Err(ProvisionError::TooLarge {
            actual: bytes.len() as u64,
            max: MAX_SIDECAR_BYTES,
        });
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| ProvisionError::InvalidExpectedDigest)?;
    let token = text
        .split_whitespace()
        .next()
        .ok_or(ProvisionError::InvalidExpectedDigest)?;
    normalize_sha256_hex(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::provision::sha256_hex_bytes;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

    struct ScratchDir(PathBuf);

    impl ScratchDir {
        fn new(label: &str) -> Self {
            #[cfg(windows)]
            let base = std::env::temp_dir();
            #[cfg(not(windows))]
            let base =
                fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
            let dir = base.join(format!(
                "oot-relay-discover-{label}-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn discover_returns_none_when_no_bundled_binary_exists() {
        let dir = ScratchDir::new("absent");
        let launcher = dir.0.join("oot-universal");
        fs::write(&launcher, b"launcher").unwrap();
        assert_eq!(discover_bundled_save_relay(&launcher).unwrap(), None);
    }

    #[test]
    fn discover_linux_sibling_layout_and_upper_hex_sidecar() {
        let dir = ScratchDir::new("linux");
        let bin_dir = dir.0.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let launcher = bin_dir.join("oot-universal");
        let relay = bin_dir.join("save-relay");
        let payload = b"fake-save-relay-linux";
        let digest = sha256_hex_bytes(payload);
        fs::write(&launcher, b"launcher").unwrap();
        fs::write(&relay, payload).unwrap();
        fs::write(
            bin_dir.join("save-relay.sha256"),
            format!("{}  save-relay\n", digest.to_ascii_uppercase()),
        )
        .unwrap();

        let discovered = discover_bundled_save_relay(&launcher)
            .unwrap()
            .expect("bundled relay should be discovered");
        assert_eq!(discovered.binary_path, relay);
        assert_eq!(discovered.expected_sha256, digest);
    }

    #[test]
    fn discover_windows_exe_layout_on_any_host() {
        let dir = ScratchDir::new("windows");
        let launcher = dir.0.join("oot-universal.exe");
        let relay = dir.0.join("save-relay.exe");
        let payload = b"fake-save-relay-win";
        let digest = sha256_hex_bytes(payload);
        fs::write(&launcher, b"launcher").unwrap();
        fs::write(&relay, payload).unwrap();
        fs::write(
            dir.0.join("save-relay.exe.sha256"),
            format!("{digest}  save-relay.exe\n"),
        )
        .unwrap();

        let discovered = discover_bundled_save_relay(&launcher)
            .unwrap()
            .expect("windows bundled relay should be discovered");
        assert_eq!(discovered.binary_path, relay);
        assert_eq!(discovered.expected_sha256, digest);
    }

    #[test]
    fn discover_macos_app_bundle_uses_resources_sidecar() {
        let dir = ScratchDir::new("macos");
        let macos_dir = dir.0.join("OOT Universal.app/Contents/MacOS");
        let resources_dir = dir.0.join("OOT Universal.app/Contents/Resources");
        fs::create_dir_all(&macos_dir).unwrap();
        fs::create_dir_all(&resources_dir).unwrap();
        let launcher = macos_dir.join("oot-universal");
        let relay = macos_dir.join("save-relay");
        let payload = b"fake-save-relay-macos";
        let digest = sha256_hex_bytes(payload);
        fs::write(&launcher, b"launcher").unwrap();
        fs::write(&relay, payload).unwrap();
        fs::write(
            resources_dir.join("save-relay.sha256"),
            format!("{digest}  ../MacOS/save-relay\n"),
        )
        .unwrap();

        let discovered = discover_bundled_save_relay(&launcher)
            .unwrap()
            .expect("macOS bundled relay should be discovered");
        assert_eq!(discovered.binary_path, relay);
        assert_eq!(discovered.expected_sha256, digest);
    }

    #[test]
    fn discover_fails_closed_on_missing_sidecar_bad_digest_tamper_and_symlink() {
        let dir = ScratchDir::new("fail-closed");
        let launcher = dir.0.join("oot-universal");
        let relay = dir.0.join("save-relay");
        let sidecar = dir.0.join("save-relay.sha256");
        fs::write(&launcher, b"launcher").unwrap();
        fs::write(&relay, b"original-relay").unwrap();

        // Missing sidecar -> fail closed (M10 path-free).
        let err = discover_bundled_save_relay(&launcher).unwrap_err();
        assert!(matches!(err, ProvisionError::Io(io::ErrorKind::NotFound)));
        assert!(!err
            .to_string()
            .contains(&dir.0.to_string_lossy().to_string()));

        // Malformed sidecar -> InvalidExpectedDigest.
        fs::write(&sidecar, "not-a-valid-sha256  save-relay\n").unwrap();
        let err = discover_bundled_save_relay(&launcher).unwrap_err();
        assert!(matches!(err, ProvisionError::InvalidExpectedDigest));

        // Tampered binary vs digest -> DigestMismatch.
        let wrong_digest = sha256_hex_bytes(b"different-bytes");
        fs::write(&sidecar, format!("{wrong_digest}  save-relay\n")).unwrap();
        let err = discover_bundled_save_relay(&launcher).unwrap_err();
        assert!(matches!(err, ProvisionError::DigestMismatch { .. }));
        assert!(!err
            .to_string()
            .contains(&dir.0.to_string_lossy().to_string()));

        // Symlink binary -> SymlinkOrReparsePoint.
        #[cfg(unix)]
        {
            let real_bin = dir.0.join("real-save-relay");
            fs::rename(&relay, &real_bin).unwrap();
            std::os::unix::fs::symlink(&real_bin, &relay).unwrap();
            let valid_digest = sha256_hex_bytes(b"original-relay");
            fs::write(&sidecar, format!("{valid_digest}  save-relay\n")).unwrap();
            let err = discover_bundled_save_relay(&launcher).unwrap_err();
            assert!(matches!(err, ProvisionError::SymlinkOrReparsePoint));

            // Regular binary with symlink sidecar -> SymlinkOrReparsePoint.
            fs::remove_file(&relay).unwrap();
            fs::rename(&real_bin, &relay).unwrap();
            let real_sidecar = dir.0.join("real.sha256");
            fs::rename(&sidecar, &real_sidecar).unwrap();
            std::os::unix::fs::symlink(&real_sidecar, &sidecar).unwrap();
            let err = discover_bundled_save_relay(&launcher).unwrap_err();
            assert!(matches!(err, ProvisionError::SymlinkOrReparsePoint));
        }
    }
}
