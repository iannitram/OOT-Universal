use super::*;
#[cfg(any(target_os = "macos", target_os = "android"))]
use crate::services::RuntimeShaderPrepHook;

/// Builds a [`ProductionSetupService`] on Linux, macOS, Android, and Windows, attaching [`RuntimeShaderPrepHook`] when `--prepare-shaders` is set.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub fn build_production_setup_service(
    config: &HeadlessConfig,
    explicit: Option<ProductionSetupConfig>,
) -> Result<ProductionSetupService, HeadlessError> {
    let prod_cfg = match explicit {
        Some(cfg) => cfg,
        None => build_cli_production_setup_config(config)?,
    };
    if config.prepare_shaders {
        Ok(ProductionSetupService::with_shader_prep_hook(
            prod_cfg,
            Box::new(RuntimeShaderPrepHook::new()),
        ))
    } else {
        Ok(ProductionSetupService::new(prod_cfg))
    }
}

/// Returns [`SetupServiceError::UnsupportedOnHost`] on targets outside the 4 active 1.0 platforms (Linux, macOS, Android, Windows).
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
pub fn build_production_setup_service(
    _config: &HeadlessConfig,
    explicit: Option<ProductionSetupConfig>,
) -> Result<ProductionSetupService, HeadlessError> {
    let _ = explicit;
    Err(HeadlessError::Setup(SetupServiceError::UnsupportedOnHost))
}

/// Opens and reads `--patch-manifest` up to 1 MiB after verifying non-symlink/non-reparse parent
/// directories and file identity (`(dev, ino)` on Unix; reparse-point check on Windows).
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn read_verified_patch_manifest_text(manifest_path: &Path) -> Result<String, HeadlessError> {
    use super::layout::is_symlink_or_reparse_meta;
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

    let mut cursor = PathBuf::new();
    if let Some(parent) = manifest_path.parent() {
        for component in parent.components() {
            cursor.push(component.as_os_str());
            if matches!(component, Component::Prefix(_)) {
                continue;
            }
            match std::fs::symlink_metadata(&cursor) {
                Ok(meta) => {
                    if is_symlink_or_reparse_meta(&meta) || !meta.is_dir() {
                        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                            "patch manifest parent directories must not be symlinks or reparse points",
                        )));
                    }
                }
                Err(_) => {
                    return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                        "patch manifest parent directory does not exist",
                    )));
                }
            }
        }
    }

    let sym_meta = std::fs::symlink_metadata(manifest_path).map_err(|_| {
        HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest must be an existing regular non-symlink file",
        ))
    })?;
    if is_symlink_or_reparse_meta(&sym_meta) || !sym_meta.file_type().is_file() {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest must be an existing regular non-symlink file",
        )));
    }

    let file = std::fs::File::open(manifest_path)?;
    let open_meta = file.metadata()?;
    #[cfg(windows)]
    if !open_meta.file_type().is_file() || is_symlink_or_reparse_meta(&open_meta) {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest changed or resolved through a reparse point during open",
        )));
    }
    #[cfg(unix)]
    if !open_meta.file_type().is_file()
        || open_meta.dev() != sym_meta.dev()
        || open_meta.ino() != sym_meta.ino()
    {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest changed or resolved through a symlink during open",
        )));
    }

    let mut bytes = Vec::new();
    file.take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest exceeds 1 MiB limit",
        )));
    }
    String::from_utf8(bytes).map_err(|_| {
        HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest must be UTF-8",
        ))
    })
}

/// Resolves the default Windows application root (`<data_home>\OOT-Universal` or
/// `%LOCALAPPDATA%\OOT-Universal`) used for zero-flag Windows production setup and toolchain provisioning.
#[cfg(windows)]
pub fn default_windows_app_root(config: &HeadlessConfig) -> Option<PathBuf> {
    config
        .data_home
        .as_ref()
        .map(|d| d.join("OOT-Universal"))
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .filter(|v| !v.is_empty())
                .map(|base| PathBuf::from(base).join("OOT-Universal"))
        })
}

/// Resolves the managed Windows toolchain root directory (`<rx_cpm.parent()>` when `--rx-cpm .../cpm`
/// is supplied, else `<default_windows_app_root>/toolchain`).
#[cfg(windows)]
pub fn resolve_windows_toolchain_root(config: &HeadlessConfig) -> Option<PathBuf> {
    if let Some(rx_cpm) = &config.rx_cpm {
        if rx_cpm.file_name() == Some(OsStr::new("cpm")) {
            if let Some(parent) = rx_cpm.parent().filter(|p| !p.as_os_str().is_empty()) {
                return Some(parent.to_path_buf());
            }
        }
    }
    default_windows_app_root(config).map(|root| root.join("toolchain"))
}

/// Provisions the 5 SHA-256-pinned Windows `x86_64` ProjectReLink builder-part archives into
/// the managed toolchain root if `.provisioned.v1` is absent or incomplete.
#[cfg(windows)]
pub fn ensure_windows_toolchain_provisioned(
    config: &HeadlessConfig,
) -> Result<oot_build_probe::windows_provision::WindowsProvisionReport, HeadlessError> {
    use oot_build_probe::windows_provision::{
        provision_windows_relink_toolchain, WindowsProvisionOptions,
    };

    let toolchain_root = resolve_windows_toolchain_root(config).ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig(
            "missing LOCALAPPDATA or --data-home for Windows toolchain provisioning",
        ),
    ))?;
    let options = WindowsProvisionOptions::default();
    provision_windows_relink_toolchain(
        &toolchain_root,
        &options,
        &mut |msg| {
            eprintln!("oot-launcher toolchain: {}", redact_host_paths(msg));
        },
        &mut || false,
    )
    .map_err(|err| HeadlessError::ToolchainProvision(redact_host_paths(&err.to_string())))
}

/// Returns `true` when the managed Windows toolchain should be auto-provisioned before
/// production setup (explicit `--provision-windows-toolchain`, or default managed toolchain root
/// without explicit `--tool-search-dir` when `.provisioned.v1` is not yet present).
#[cfg(windows)]
pub fn should_auto_provision_windows_toolchain(config: &HeadlessConfig) -> bool {
    use oot_build_probe::windows_provision::WindowsToolchainLayout;

    if config.provision_windows_toolchain {
        return true;
    }
    if !config.tool_search_dirs.is_empty() {
        return false;
    }
    resolve_windows_toolchain_root(config)
        .is_some_and(|root| !WindowsToolchainLayout::from_root(root).is_provisioned())
}

/// Formats a path-free summary of a Windows toolchain provisioning run.
#[cfg(windows)]
pub fn render_windows_provision_summary(
    report: &oot_build_probe::windows_provision::WindowsProvisionReport,
) -> String {
    format!(
        "windows_toolchain.already_provisioned={}\nwindows_toolchain.downloaded={}\nwindows_toolchain.reused={}\nwindows_toolchain.extracted={}\n",
        report.already_provisioned,
        report.downloaded_parts.len(),
        report.reused_cached_archives.len(),
        report.extracted_parts.len()
    )
}

/// Discovers a non-Linux Windows FFmpeg prefix under `<rx_cpm>/ffmpeg/<entry>` matching `nx2/build.py`.
#[cfg(windows)]
fn discover_windows_ffmpeg_prefix(rx_cpm: &Path) -> PathBuf {
    let ffmpeg_root = rx_cpm.join("ffmpeg");
    if let Ok(entries) = std::fs::read_dir(&ffmpeg_root) {
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| !s.to_ascii_lowercase().contains("linux"))
                    .unwrap_or(false)
                    && p.join("lib").is_dir()
            })
            .collect();
        candidates.sort();
        if let Some(first) = candidates.into_iter().next() {
            return first;
        }
    }
    ffmpeg_root.join("win64")
}

/// Constructs [`ProductionSetupConfig`] from validated CLI arguments on Windows, filling
/// `%LOCALAPPDATA%\OOT-Universal\` defaults and the embedded adaptive controller-prompts patch
/// manifest when omitted.
#[cfg(windows)]
fn build_cli_production_setup_config(
    config: &HeadlessConfig,
) -> Result<ProductionSetupConfig, HeadlessError> {
    use crate::services::WindowsCpmProvisionConfig;
    use oot_build_probe::prepare_cpm::PREPARE_CPM_HEADERS_LOG_NAME;
    use oot_build_probe::relink_source::PatchManifest;
    use oot_build_probe::windows_toolchain::WindowsToolchainSpec;

    let app_root = default_windows_app_root(config);
    let extracted_dir = config
        .extracted_dir
        .clone()
        .or_else(|| app_root.as_ref().map(|r| r.join("build").join("extracted")))
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --extracted-dir for production setup",
        )))?;
    let git_dir = config
        .git_dir
        .clone()
        .or_else(|| {
            app_root
                .as_ref()
                .map(|r| r.join("build").join("relink.git"))
                .filter(|p| p.is_dir())
        })
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --git-dir for production setup",
        )))?;
    let source_staging_root = config
        .source_staging_root
        .clone()
        .or_else(|| app_root.as_ref().map(|r| r.join("build").join("source")))
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --source-staging-root for production setup",
        )))?;
    let output_root = config
        .output_root
        .clone()
        .or_else(|| app_root.as_ref().map(|r| r.join("generations")))
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --output-root for production setup",
        )))?;
    let rx_cpm = config
        .rx_cpm
        .clone()
        .or_else(|| app_root.as_ref().map(|r| r.join("toolchain").join("cpm")))
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --rx-cpm for production setup",
        )))?;
    let work_dir = config
        .toolchain_work_dir
        .clone()
        .or_else(|| app_root.as_ref().map(|r| r.join("build").join("work")))
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --toolchain-work-dir for production setup",
        )))?;
    let tool_search_dirs = if !config.tool_search_dirs.is_empty() {
        config.tool_search_dirs.clone()
    } else if let Some(root) = &app_root {
        vec![
            root.join("toolchain").join("llvm-mingw").join("bin"),
            root.join("toolchain").join("python"),
        ]
    } else {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --tool-search-dir for production setup",
        )));
    };

    let (patch_manifest, patch_dir) = if let Some(manifest_path) = &config.patch_manifest {
        let text = read_verified_patch_manifest_text(manifest_path)?;
        let parsed = PatchManifest::parse(&text).map_err(|_| {
            HeadlessError::Setup(SetupServiceError::InvalidConfig("invalid patch manifest"))
        })?;
        let dir = config
            .patch_dir
            .clone()
            .or_else(|| manifest_path.parent().map(Path::to_path_buf))
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --patch-dir for production setup",
            )))?;
        (parsed, dir)
    } else {
        // Apply the embedded adaptive controller-prompts patch series by default.
        let dir = config
            .patch_dir
            .clone()
            .or_else(|| app_root.as_ref().map(|r| r.join("build").join("patches")))
            .unwrap_or_else(|| work_dir.join("patches"));
        let manifest =
            oot_build_probe::relink_source::write_default_relink_patches(&dir).map_err(|_| {
                HeadlessError::Setup(SetupServiceError::InvalidConfig(
                    "failed to write default relink patches",
                ))
            })?;
        (manifest, dir)
    };

    let ffmpeg_prefix = discover_windows_ffmpeg_prefix(&rx_cpm);
    let mut toolchain = WindowsToolchainSpec::new(
        tool_search_dirs.clone(),
        rx_cpm.clone(),
        ffmpeg_prefix,
        work_dir.clone(),
    );
    if let Some(cpuinfo) = &config.cpuinfo_path {
        toolchain.cpuinfo_path = Some(cpuinfo.clone());
    }

    let mut prod_cfg = ProductionSetupConfig::new(
        extracted_dir,
        toolchain,
        git_dir,
        patch_manifest,
        patch_dir,
        source_staging_root,
        output_root,
    );
    prod_cfg.nup_path = config.setup_nup.clone();
    if let Some(tc_parent) = rx_cpm.parent() {
        let mingw_candidate = tc_parent.join("llvm-mingw");
        if mingw_candidate.is_dir() {
            prod_cfg.mingw_root = Some(mingw_candidate);
        }
    }

    if config.provision_toolchains || config.cpm_base_url.is_some() {
        let log_path = work_dir
            .join("provision-logs")
            .join(PREPARE_CPM_HEADERS_LOG_NAME);
        let mut cpm_cfg =
            WindowsCpmProvisionConfig::new(rx_cpm, tool_search_dirs).with_log_path(log_path);
        if let Some(base_url) = &config.cpm_base_url {
            cpm_cfg = cpm_cfg.with_base_url(base_url.clone());
        }
        prod_cfg.cpm_provision = Some(cpm_cfg);
    }

    Ok(prod_cfg)
}

/// Chooses a memory-safe default parallel compile job count (`2..=4`) for Linux
/// `nx2/make_game.py` builds: keeps 8-thread handhelds at `2` jobs while allowing
/// 16+ thread Linux handhelds/desktops to use `4` jobs (~2x faster full builds).
#[cfg(target_os = "linux")]
pub fn default_linux_build_jobs(available_threads: usize) -> u32 {
    (available_threads / 4).clamp(2, 4) as u32
}

/// Constructs [`ProductionSetupConfig`] from validated CLI arguments on Linux.
#[cfg(target_os = "linux")]
pub fn build_cli_production_setup_config(
    config: &HeadlessConfig,
) -> Result<ProductionSetupConfig, HeadlessError> {
    use oot_build_probe::relink_source::PatchManifest;
    use oot_build_probe::toolchain::ToolchainSpec;

    let extracted_dir = config.extracted_dir.clone().ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig("missing --extracted-dir for production setup"),
    ))?;
    let git_dir =
        config
            .git_dir
            .clone()
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --git-dir for production setup",
            )))?;
    let work_dir = config
        .toolchain_work_dir
        .clone()
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --toolchain-work-dir for production setup",
        )))?;
    let source_staging_root = config
        .source_staging_root
        .clone()
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --source-staging-root for production setup",
        )))?;
    let output_root = config.output_root.clone().ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig("missing --output-root for production setup"),
    ))?;
    let rx_cpm =
        config
            .rx_cpm
            .clone()
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --rx-cpm for production setup",
            )))?;
    if config.tool_search_dirs.is_empty() {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --tool-search-dir for production setup",
        )));
    }

    let (patch_manifest, patch_dir) = if let Some(manifest_path) = &config.patch_manifest {
        let dir = config.patch_dir.clone().ok_or(HeadlessError::Setup(
            SetupServiceError::InvalidConfig("missing --patch-dir for production setup"),
        ))?;
        let text = read_verified_patch_manifest_text(manifest_path)?;
        let manifest = PatchManifest::parse(&text).map_err(|_| {
            HeadlessError::Setup(SetupServiceError::InvalidConfig("invalid patch manifest"))
        })?;
        (manifest, dir)
    } else {
        let dir = config
            .patch_dir
            .clone()
            .unwrap_or_else(|| work_dir.join("patches"));
        let manifest = oot_build_probe::relink_source::write_default_linux_relink_patches(&dir)
            .map_err(|_| {
                HeadlessError::Setup(SetupServiceError::InvalidConfig(
                    "failed to materialize default linux patches",
                ))
            })?;
        (manifest, dir)
    };

    let mut toolchain = ToolchainSpec::new(
        config.tool_search_dirs.clone(),
        rx_cpm.clone(),
        work_dir.clone(),
    );
    if let Some(cpuinfo) = &config.cpuinfo_path {
        toolchain.cpuinfo_path = cpuinfo.clone();
    }

    let mut prod_cfg = ProductionSetupConfig::new(
        extracted_dir,
        toolchain,
        git_dir,
        patch_manifest,
        patch_dir,
        source_staging_root,
        output_root,
    );
    prod_cfg.nup_path = config.setup_nup.clone();
    prod_cfg.jobs = default_linux_build_jobs(
        std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(8),
    );

    if config.provision_toolchains || config.cpm_base_url.is_some() {
        use oot_build_probe::prepare_cpm::CpmProvisionSpec;
        use oot_build_probe::provision::ProvisionSpec;

        let mut tool_path = config.tool_search_dirs.clone();
        for sys_dir in [PathBuf::from("/usr/bin"), PathBuf::from("/bin")] {
            if !tool_path.contains(&sys_dir) && tool_path.len() < 32 {
                tool_path.push(sys_dir);
            }
        }
        let flatpak_path = tool_path
            .iter()
            .map(|d| d.join("flatpak"))
            .find(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from("/usr/bin/flatpak"));
        let home_dir = config
            .steam_home
            .clone()
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| work_dir.join("home"));
        let data_home = config
            .data_home
            .clone()
            .or_else(|| {
                std::env::var_os("XDG_DATA_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| home_dir.join(".local/share"));
        let venv_dir = work_dir.join("python-venv");
        let log_dir = work_dir.join("provision-logs");

        let mut cpm_spec = CpmProvisionSpec::new(rx_cpm);
        if let Some(base_url) = &config.cpm_base_url {
            cpm_spec = cpm_spec.with_base_url(base_url.clone());
        }
        let mut prov_spec =
            ProvisionSpec::new(flatpak_path, home_dir, data_home, venv_dir, log_dir)
                .with_cpm(cpm_spec);
        prov_spec.tool_path = tool_path;
        prod_cfg.provision = Some(prov_spec);
    }

    Ok(prod_cfg)
}

/// Initializes [`SettingsService`] when `--settings-path` or `--config-home` is configured.
pub fn init_settings_service(
    config: &HeadlessConfig,
    user_dir: Option<&Path>,
) -> Result<Option<SettingsService>, HeadlessError> {
    let store = if let Some(path) = &config.settings_path {
        SettingsStore::File(path.clone())
    } else if let Some(cfg_home) = &config.config_home {
        #[cfg(target_os = "linux")]
        {
            SettingsStore::XdgConfig {
                xdg_config_home: Some(cfg_home.as_os_str().to_owned()),
                home: None,
            }
        }
        #[cfg(target_os = "macos")]
        {
            SettingsStore::MacosAppSupport(cfg_home.clone())
        }
        #[cfg(target_os = "android")]
        {
            SettingsStore::AndroidFilesDir(cfg_home.clone())
        }
        #[cfg(windows)]
        {
            SettingsStore::WindowsLocalAppData(Some(cfg_home.as_os_str().to_owned()))
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "android",
            windows
        )))]
        {
            SettingsStore::File(cfg_home.join("oot-universal/settings.json"))
        }
    } else if config.allow_host_autodiscover() {
        match SettingsStore::default_for_host() {
            Some(store) => store,
            None => return Ok(None),
        }
    } else {
        return Ok(None);
    };

    let placeholder_exe = fallback_abs_path("relink");
    let placeholder_user = fallback_abs_path("saves");
    let exe = config.runtime.clone().unwrap_or(placeholder_exe);
    let saves = user_dir.map(Path::to_path_buf).unwrap_or(placeholder_user);

    Ok(Some(SettingsService::start(store, exe, saves)?))
}

/// Builds a deterministic synthetic absolute path under the platform root for placeholder service args.
fn fallback_abs_path(leaf: &str) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(format!(r"C:\oot-universal\{leaf}"))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(format!("/oot-universal/{leaf}"))
    }
}

/// Discovers a macOS FFmpeg prefix under `<rx_cpm>/ffmpeg/<entry>` or falls back to `<rx_cpm>/ffmpeg/macos-arm64`.
#[cfg(target_os = "macos")]
fn discover_macos_ffmpeg_prefix(rx_cpm: &Path) -> PathBuf {
    let ffmpeg_root = rx_cpm.join("ffmpeg");
    if let Ok(entries) = std::fs::read_dir(&ffmpeg_root) {
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| {
                        let lower = s.to_ascii_lowercase();
                        !lower.contains("linux") && !lower.contains("win")
                    })
                    .unwrap_or(false)
                    && p.join("lib").is_dir()
            })
            .collect();
        candidates.sort();
        if let Some(first) = candidates.into_iter().next() {
            return first;
        }
    }
    ffmpeg_root.join("macos-arm64")
}

/// Constructs [`ProductionSetupConfig`] from validated CLI arguments on macOS Apple Silicon (`arm64`).
#[cfg(target_os = "macos")]
fn build_cli_production_setup_config(
    config: &HeadlessConfig,
) -> Result<ProductionSetupConfig, HeadlessError> {
    use crate::services::MacosCpmProvisionConfig;
    use oot_build_probe::macos_toolchain::MacosToolchainSpec;
    use oot_build_probe::prepare_cpm::PREPARE_CPM_HEADERS_LOG_NAME;
    use oot_build_probe::relink_source::PatchManifest;

    let extracted_dir = config.extracted_dir.clone().ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig("missing --extracted-dir for production setup"),
    ))?;
    let git_dir =
        config
            .git_dir
            .clone()
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --git-dir for production setup",
            )))?;
    let patch_dir =
        config
            .patch_dir
            .clone()
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --patch-dir for production setup",
            )))?;
    let manifest_path = config.patch_manifest.clone().ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig("missing --patch-manifest for production setup"),
    ))?;
    let source_staging_root = config
        .source_staging_root
        .clone()
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --source-staging-root for production setup",
        )))?;
    let output_root = config.output_root.clone().ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig("missing --output-root for production setup"),
    ))?;
    let rx_cpm =
        config
            .rx_cpm
            .clone()
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --rx-cpm for production setup",
            )))?;
    let work_dir = config
        .toolchain_work_dir
        .clone()
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --toolchain-work-dir for production setup",
        )))?;
    if config.tool_search_dirs.is_empty() {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --tool-search-dir for production setup",
        )));
    }

    let text = read_verified_patch_manifest_text(&manifest_path)?;
    let patch_manifest = PatchManifest::parse(&text).map_err(|_| {
        HeadlessError::Setup(SetupServiceError::InvalidConfig("invalid patch manifest"))
    })?;

    let ffmpeg_prefix = discover_macos_ffmpeg_prefix(&rx_cpm);
    let toolchain = MacosToolchainSpec::new(
        config.tool_search_dirs.clone(),
        rx_cpm.clone(),
        ffmpeg_prefix,
        work_dir.clone(),
    );

    let mut prod_cfg = ProductionSetupConfig::new(
        extracted_dir,
        toolchain,
        git_dir,
        patch_manifest,
        patch_dir,
        source_staging_root,
        output_root,
    );
    prod_cfg.nup_path = config.setup_nup.clone();

    if config.provision_toolchains || config.cpm_base_url.is_some() {
        let log_path = work_dir
            .join("provision-logs")
            .join(PREPARE_CPM_HEADERS_LOG_NAME);
        let mut cpm_cfg = MacosCpmProvisionConfig::new(rx_cpm, config.tool_search_dirs.clone())
            .with_log_path(log_path);
        if let Some(base_url) = &config.cpm_base_url {
            cpm_cfg = cpm_cfg.with_base_url(base_url.clone());
        }
        prod_cfg.cpm_provision = Some(cpm_cfg);
    }

    Ok(prod_cfg)
}

/// Constructs [`ProductionSetupConfig`] from validated CLI arguments on Android ARM64 (`aarch64-linux-android24+`).
#[cfg(target_os = "android")]
fn build_cli_production_setup_config(
    config: &HeadlessConfig,
) -> Result<ProductionSetupConfig, HeadlessError> {
    use crate::services::AndroidCpmProvisionConfig;
    use oot_build_probe::android_toolchain::AndroidToolchainSpec;
    use oot_build_probe::prepare_cpm::PREPARE_CPM_HEADERS_LOG_NAME;
    use oot_build_probe::relink_source::PatchManifest;

    let extracted_dir = config.extracted_dir.clone().ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig("missing --extracted-dir for production setup"),
    ))?;
    let git_dir =
        config
            .git_dir
            .clone()
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --git-dir for production setup",
            )))?;
    let patch_dir =
        config
            .patch_dir
            .clone()
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --patch-dir for production setup",
            )))?;
    let manifest_path = config.patch_manifest.clone().ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig("missing --patch-manifest for production setup"),
    ))?;
    let source_staging_root = config
        .source_staging_root
        .clone()
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --source-staging-root for production setup",
        )))?;
    let output_root = config.output_root.clone().ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig("missing --output-root for production setup"),
    ))?;
    let rx_cpm =
        config
            .rx_cpm
            .clone()
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --rx-cpm for production setup",
            )))?;
    let work_dir = config
        .toolchain_work_dir
        .clone()
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --toolchain-work-dir for production setup",
        )))?;
    if config.tool_search_dirs.is_empty() {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --tool-search-dir for production setup",
        )));
    }

    let text = read_verified_patch_manifest_text(&manifest_path)?;
    let patch_manifest = PatchManifest::parse(&text).map_err(|_| {
        HeadlessError::Setup(SetupServiceError::InvalidConfig("invalid patch manifest"))
    })?;

    // Derive isolated `:compiler` sandbox root from toolchain work dir parent (`#198`).
    let compiler_sandbox_root = work_dir.join("compiler-sandbox");
    let toolchain = AndroidToolchainSpec::new(
        compiler_sandbox_root.clone(),
        config.tool_search_dirs.clone(),
        rx_cpm.clone(),
        work_dir.clone(),
    );

    let mut prod_cfg = ProductionSetupConfig::new(
        extracted_dir,
        compiler_sandbox_root,
        toolchain,
        git_dir,
        patch_manifest,
        patch_dir,
        source_staging_root,
        output_root,
    );
    prod_cfg.nup_path = config.setup_nup.clone();

    if config.provision_toolchains || config.cpm_base_url.is_some() {
        let log_path = work_dir
            .join("provision-logs")
            .join(PREPARE_CPM_HEADERS_LOG_NAME);
        let mut cpm_cfg = AndroidCpmProvisionConfig::new(rx_cpm, config.tool_search_dirs.clone())
            .with_log_path(log_path);
        if let Some(base_url) = &config.cpm_base_url {
            cpm_cfg = cpm_cfg.with_base_url(base_url.clone());
        }
        prod_cfg.cpm_provision = Some(cpm_cfg);
    }

    Ok(prod_cfg)
}
