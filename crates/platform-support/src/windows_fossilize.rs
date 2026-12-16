// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
#![deny(missing_docs)]
// Copyright (c) ProjectReLink contributors
// Adapted from pixl27/ProjectReLink host/steam_shader_env.h at
// 6522f22aff59a933339404b77c321ff93d752c86 (present on main at
// 54c76d55c8182a9eaca0db82a12c438842236038).
// See repository root LICENSE (GPL-3.0).
//! Pure launch-environment sanitizer and overlay for suppressing incompatible
//! Steam Fossilize and shader-precache environment overrides on Windows and
//! desktop launches.
//!
//! When a non-Steam Vulkan application launches under the Steam client with
//! Shader Pre-Caching active, Steam injects
//! `ENABLE_VK_LAYER_VALVE_steam_fossilize_1=1` alongside NVIDIA GLCache
//! redirections (`__GL_SHADER_DISK_CACHE_PATH` pointing into `shadercache` and
//! `steamapp_*` cache names). Without suppression, the Fossilize layer
//! intercepts pipeline creation and serializes every Vulkan pipeline while
//! bypassing prepared driver caches.
//!
//! This module classifies inherited environment pairs without OS syscalls,
//! emits the deterministic suppression overlay
//! (`ENABLE_VK_LAYER_VALVE_steam_fossilize_1=0`,
//! `STEAM_DISABLE_SHADER_PRECACHE=1`, and
//! `DISABLE_VK_LAYER_VALVE_steam_fossilize_1=1`), strips Steam-injected NVIDIA
//! cache overrides unless a warm cache observation indicates preserving them,
//! and honors explicit caller opt-ins.

/// Environment variable that enables Valve's Fossilize Vulkan layer (`1` / `0`).
pub const ENV_ENABLE_FOSSILIZE: &str = "ENABLE_VK_LAYER_VALVE_steam_fossilize_1";

/// Environment variable that explicitly disables Valve's Fossilize Vulkan layer.
pub const ENV_DISABLE_FOSSILIZE: &str = "DISABLE_VK_LAYER_VALVE_steam_fossilize_1";

/// Environment variable instructing the runtime/launcher layer to disable Steam shader precaching.
pub const ENV_STEAM_DISABLE_PRECACHE: &str = "STEAM_DISABLE_SHADER_PRECACHE";

/// Launcher-level caller opt-in variable preserving inherited Fossilize / precache behavior when `"1"`.
pub const ENV_CALLER_ALLOW_FOSSILIZE: &str = "OOT_ALLOW_STEAM_FOSSILIZE";

/// NVIDIA driver disk-cache directory override variable.
pub const ENV_NV_CACHE_PATH: &str = "__GL_SHADER_DISK_CACHE_PATH";

/// NVIDIA driver writable disk-cache application name variable.
pub const ENV_NV_APP_NAME: &str = "__GL_SHADER_DISK_CACHE_APP_NAME";

/// NVIDIA driver primary read-only disk-cache application name variable.
pub const ENV_NV_RO_APP_NAME: &str = "__GL_SHADER_DISK_CACHE_READ_ONLY_APP_NAME";

/// NVIDIA driver secondary read-only disk-cache application name variable.
pub const ENV_NV_RO_APP_NAME_2: &str = "__GL_SHADER_DISK_CACHE_READ_ONLY_APP_NAME_2";

/// Byte threshold (`512 MiB`) from `steam_shader_env.h` above which a Steam-managed
/// NVIDIA `GLCache` directory is treated as warm and preserved.
pub const WARM_STEAM_GLCACHE_BYTES: u64 = 512 * 1024 * 1024;

/// Caller override policy controlling whether Steam Fossilize suppression runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FossilizeCallerPolicy {
    /// Default policy: suppress Steam Fossilize and shader-precache overrides
    /// whenever launching under Steam unless `OOT_ALLOW_STEAM_FOSSILIZE=1` is set.
    #[default]
    SuppressUnderSteam,
    /// Caller explicitly opted into keeping Steam Fossilize / shader precaching active.
    ExplicitOptIn,
}

/// Injected filesystem observation for NVIDIA's `GLCache` state, avoiding direct
/// Win32 filesystem calls in platform-agnostic environment planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NvidiaCacheObservation {
    /// Cache directory is known to be absent or empty (`0` bytes); safe to drop Steam overrides.
    #[default]
    ColdOrAbsent,
    /// Total regular-file byte count observed inside a Steam-specific `GLCache` tree.
    SteamCacheBytes(u64),
    /// Whether one or more Steam-named `<app_name>.bin` cache files exist and are non-empty.
    NamedCachePopulated(bool),
    /// Cache inspection failed or hit a reparse/depth limit; keep NVIDIA overrides conservatively.
    UnknownOrInaccessible,
}

impl NvidiaCacheObservation {
    /// Returns `true` when `steam_shader_env_keep_nv` semantics require keeping
    /// the inherited NVIDIA cache environment variables.
    pub fn should_preserve_nvidia_overrides(self, plan: &SteamShaderEnvPlan) -> bool {
        if !plan.has_nvidia_drops() {
            return false;
        }
        match self {
            Self::ColdOrAbsent => false,
            Self::SteamCacheBytes(bytes) => {
                if plan.drop_nv_path {
                    bytes >= WARM_STEAM_GLCACHE_BYTES
                } else {
                    bytes > 0
                }
            }
            Self::NamedCachePopulated(populated) => populated,
            Self::UnknownOrInaccessible => true,
        }
    }
}

/// Per-variable classification matching `SteamShaderEnvPlan` in `steam_shader_env.h`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SteamShaderEnvPlan {
    /// Whether the process environment indicates a launch under the Steam client.
    pub launched_under_steam: bool,
    /// Whether `ENABLE_VK_LAYER_VALVE_steam_fossilize_1` was injected as enabled.
    pub drop_fossilize: bool,
    /// Whether `__GL_SHADER_DISK_CACHE_PATH` points at a Steam `shadercache` directory.
    pub drop_nv_path: bool,
    /// Whether `__GL_SHADER_DISK_CACHE_APP_NAME` carries a `steamapp_` prefix.
    pub drop_nv_app_name: bool,
    /// Whether `__GL_SHADER_DISK_CACHE_READ_ONLY_APP_NAME` carries a `steamapp_` prefix.
    pub drop_nv_ro_app_name: bool,
    /// Whether `__GL_SHADER_DISK_CACHE_READ_ONLY_APP_NAME_2` carries a `steamapp_` prefix.
    pub drop_nv_ro_app_name_2: bool,
}

impl SteamShaderEnvPlan {
    /// Returns `true` if any NVIDIA `__GL_SHADER_DISK_CACHE_*` variable was classified as Steam-injected.
    pub fn has_nvidia_drops(&self) -> bool {
        self.drop_nv_path
            || self.drop_nv_app_name
            || self.drop_nv_ro_app_name
            || self.drop_nv_ro_app_name_2
    }
}

/// Deterministic overlay and variable-removal plan produced for a child launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FossilizeSanitizedOverlay {
    /// Raw classification of the inherited Steam and NVIDIA shader variables.
    pub classification: SteamShaderEnvPlan,
    /// Whether caller opt-in preserved inherited Fossilize / precache settings.
    pub caller_opted_in: bool,
    /// Key-value environment pairs to set or overwrite on the child process.
    pub set_pairs: Vec<(String, String)>,
    /// Case-insensitive environment variable names to remove from the child process.
    pub unset_keys: Vec<String>,
}

/// Classifies explicit Steam and NVIDIA environment variable values using the
/// exact rules of `steam_shader_env_classify` in `host/steam_shader_env.h`.
pub fn classify_steam_shader_env(
    steam_app_id: Option<&str>,
    steam_game_id: Option<&str>,
    enable_fossilize: Option<&str>,
    nv_cache_path: Option<&str>,
    nv_app_name: Option<&str>,
    nv_ro_app_name: Option<&str>,
    nv_ro_app_name_2: Option<&str>,
) -> SteamShaderEnvPlan {
    let from_steam = is_non_empty(steam_app_id) || is_non_empty(steam_game_id);
    let drop_fossilize = is_nonempty_enabled(enable_fossilize);
    let drop_nv_path =
        from_steam && nv_cache_path.is_some_and(|p| contains_ascii_ci(p, "shadercache"));
    let drop_nv_app_name = nv_app_name.is_some_and(|s| starts_with_ascii_ci(s, "steamapp_"));
    let drop_nv_ro_app_name = nv_ro_app_name.is_some_and(|s| starts_with_ascii_ci(s, "steamapp_"));
    let drop_nv_ro_app_name_2 =
        nv_ro_app_name_2.is_some_and(|s| starts_with_ascii_ci(s, "steamapp_"));

    SteamShaderEnvPlan {
        launched_under_steam: from_steam
            || drop_fossilize
            || drop_nv_app_name
            || drop_nv_ro_app_name
            || drop_nv_ro_app_name_2,
        drop_fossilize,
        drop_nv_path,
        drop_nv_app_name,
        drop_nv_ro_app_name,
        drop_nv_ro_app_name_2,
    }
}

/// Computes the Steam Fossilize and shader-precache suppression overlay over an
/// arbitrary inherited `(key, value)` environment slice.
///
/// Environment variable names are matched ASCII case-insensitively to honor
/// Windows `CreateProcess` / CRT environment semantics.
pub fn compute_fossilize_overlay<K, V>(
    inherited_env: &[(K, V)],
    caller_policy: FossilizeCallerPolicy,
    nv_cache_observation: NvidiaCacheObservation,
) -> FossilizeSanitizedOverlay
where
    K: AsRef<str>,
    V: AsRef<str>,
{
    let lookup = |target: &str| -> Option<&str> {
        inherited_env
            .iter()
            .rev()
            .find(|(k, _)| k.as_ref().eq_ignore_ascii_case(target))
            .map(|(_, v)| v.as_ref())
    };

    let steam_app_id = lookup("SteamAppId");
    let steam_game_id = lookup("SteamGameId");
    let steam_client_launch = lookup("SteamClientLaunch");
    let enable_fossilize = lookup(ENV_ENABLE_FOSSILIZE);
    let nv_cache_path = lookup(ENV_NV_CACHE_PATH);
    let nv_app_name = lookup(ENV_NV_APP_NAME);
    let nv_ro_app_name = lookup(ENV_NV_RO_APP_NAME);
    let nv_ro_app_name_2 = lookup(ENV_NV_RO_APP_NAME_2);

    let mut plan = classify_steam_shader_env(
        steam_app_id,
        steam_game_id,
        enable_fossilize,
        nv_cache_path,
        nv_app_name,
        nv_ro_app_name,
        nv_ro_app_name_2,
    );
    if is_nonempty_enabled(steam_client_launch) {
        plan.launched_under_steam = true;
    }

    let env_opt_in = is_nonempty_enabled(lookup(ENV_CALLER_ALLOW_FOSSILIZE))
        || lookup(ENV_STEAM_DISABLE_PRECACHE) == Some("0");
    let caller_opted_in = caller_policy == FossilizeCallerPolicy::ExplicitOptIn || env_opt_in;

    if caller_opted_in || !plan.launched_under_steam {
        return FossilizeSanitizedOverlay {
            classification: plan,
            caller_opted_in,
            set_pairs: Vec::new(),
            unset_keys: Vec::new(),
        };
    }

    let set_pairs = vec![
        (ENV_ENABLE_FOSSILIZE.to_owned(), "0".to_owned()),
        (ENV_STEAM_DISABLE_PRECACHE.to_owned(), "1".to_owned()),
        (ENV_DISABLE_FOSSILIZE.to_owned(), "1".to_owned()),
    ];

    let mut unset_keys = Vec::new();
    if !nv_cache_observation.should_preserve_nvidia_overrides(&plan) {
        if plan.drop_nv_path {
            unset_keys.push(ENV_NV_CACHE_PATH.to_owned());
        }
        if plan.drop_nv_app_name {
            unset_keys.push(ENV_NV_APP_NAME.to_owned());
        }
        if plan.drop_nv_ro_app_name {
            unset_keys.push(ENV_NV_RO_APP_NAME.to_owned());
        }
        if plan.drop_nv_ro_app_name_2 {
            unset_keys.push(ENV_NV_RO_APP_NAME_2.to_owned());
        }
    }

    FossilizeSanitizedOverlay {
        classification: plan,
        caller_opted_in: false,
        set_pairs,
        unset_keys,
    }
}

/// Applies [`compute_fossilize_overlay`] to an inherited environment list,
/// removing case-insensitive matches for dropped or overwritten keys and
/// appending the deterministic suppression pairs.
pub fn sanitize_windows_launch_env<K, V>(
    inherited_env: &[(K, V)],
    caller_policy: FossilizeCallerPolicy,
    nv_cache_observation: NvidiaCacheObservation,
) -> Vec<(String, String)>
where
    K: AsRef<str>,
    V: AsRef<str>,
{
    let overlay = compute_fossilize_overlay(inherited_env, caller_policy, nv_cache_observation);
    if overlay.set_pairs.is_empty() && overlay.unset_keys.is_empty() {
        return inherited_env
            .iter()
            .map(|(k, v)| (k.as_ref().to_owned(), v.as_ref().to_owned()))
            .collect();
    }

    let mut result = Vec::with_capacity(inherited_env.len() + overlay.set_pairs.len());
    for (k, v) in inherited_env {
        let key = k.as_ref();
        let should_drop = overlay
            .unset_keys
            .iter()
            .any(|u| u.eq_ignore_ascii_case(key))
            || overlay
                .set_pairs
                .iter()
                .any(|(s, _)| s.eq_ignore_ascii_case(key));
        if !should_drop {
            result.push((key.to_owned(), v.as_ref().to_owned()));
        }
    }
    result.extend(overlay.set_pairs);
    result
}

/// Returns `true` when `val` is `Some` and non-empty.
fn is_non_empty(val: Option<&str>) -> bool {
    val.is_some_and(|v| !v.is_empty())
}

/// Returns `true` when `val` is `Some`, non-empty, and not `"0"`.
fn is_nonempty_enabled(val: Option<&str>) -> bool {
    val.is_some_and(|v| !v.is_empty() && v != "0")
}

/// ASCII case-insensitive prefix check (`steam_ci_starts_with`).
fn starts_with_ascii_ci(haystack: &str, prefix: &str) -> bool {
    haystack
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

/// ASCII case-insensitive substring check (`steam_ci_contains`).
fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}
