// SPDX-License-Identifier: MIT
//! Cross-platform tests for Apple Metal `U07` runtime environment assembly and cache-key hooks.
//!
//! These tests validate pure-Rust deterministic flag generation, cache-key canonicalization,
//! and host-path-free `MetalRuntimeConfig` / `build_metal_runtime_env` invariants; physical
//! Apple Silicon Metal presentation remains gated on `M16`/`M17`.

use oot_platform_support::apple_metal::{
    build_metal_runtime_env, canonicalize_metal_cache_key, AppleGpuFamily, AppleMetalTarget,
    MetalEnvError, MetalRuntimeConfig, DEFAULT_METAL_BACKEND_NAME, ENV_METAL_BACKEND,
    ENV_METAL_CACHE_DIR, ENV_METAL_CACHE_KEY, ENV_METAL_COMPILE_FLAGS,
    ENV_METAL_DEVICE_WRAPPER_TYPE, ENV_MTL_HUD_ENABLED,
};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn sample_abs_cache_dir() -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(r"C:\oot-universal\metal-cache")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/var/tmp/oot-universal/metal-cache")
    }
}

#[test]
fn build_metal_runtime_env_exports_deterministic_macos_vars_without_validation_layer() {
    let target = AppleMetalTarget::MacOs {
        min_version: "14.0".to_owned(),
        gpu_family: AppleGpuFamily::Apple7,
    };
    let cache_key = canonicalize_metal_cache_key(
        "Apple metal version 32023.196\nTarget: air64-apple-darwin23.0.0\nInstalledDir: /Users/secret/Xcode.app/Contents/Developer/Toolchains/XcodeDefault.xctoolchain/usr/metal/current/bin\n",
        "14.5",
        "23F73",
        &target,
        &[],
    );
    assert!(!cache_key.canonical_record.contains("/Users/secret"));

    let cfg = MetalRuntimeConfig::new(
        DEFAULT_METAL_BACKEND_NAME,
        sample_abs_cache_dir(),
        cache_key.sha256_hex.clone(),
        target.clone(),
    );
    let env = build_metal_runtime_env(&cfg).expect("valid MetalRuntimeConfig should succeed");
    assert!(env.windows(2).all(|w| w[0].0 < w[1].0));

    let map: BTreeMap<String, String> = env.into_iter().collect();
    assert_eq!(
        map.get(ENV_METAL_BACKEND).map(String::as_str),
        Some("metal")
    );
    assert_eq!(
        map.get(ENV_METAL_CACHE_DIR).map(String::as_str),
        sample_abs_cache_dir().to_str()
    );
    assert_eq!(
        map.get(ENV_METAL_CACHE_KEY).map(String::as_str),
        Some(cache_key.sha256_hex.as_str())
    );
    assert_eq!(
        map.get(ENV_METAL_COMPILE_FLAGS).map(String::as_str),
        Some(target.compile_flags().join(" ").as_str())
    );
    assert_eq!(map.get(ENV_MTL_HUD_ENABLED).map(String::as_str), Some("0"));
    assert!(!map.contains_key(ENV_METAL_DEVICE_WRAPPER_TYPE));
}

#[test]
fn build_metal_runtime_env_enables_validation_wrapper_and_metal4_flags_when_configured() {
    let target = AppleMetalTarget::IOs {
        min_version: "17.0".to_owned(),
        gpu_family: AppleGpuFamily::Apple9,
        metal4_language: true,
    };
    let key = "a".repeat(64);
    let cfg = MetalRuntimeConfig::new("metal-ios", sample_abs_cache_dir(), key, target)
        .with_validation_layer(true);
    let map: BTreeMap<String, String> = build_metal_runtime_env(&cfg)
        .expect("validation-layer config should succeed")
        .into_iter()
        .collect();
    assert_eq!(
        map.get(ENV_METAL_DEVICE_WRAPPER_TYPE).map(String::as_str),
        Some("1")
    );
    assert!(map[ENV_METAL_COMPILE_FLAGS].contains("-std=metal4.0"));
    assert!(map[ENV_METAL_COMPILE_FLAGS].contains("-mios-version-min=17.0"));
}

#[test]
fn build_metal_runtime_env_rejects_relative_traversal_bad_key_and_bad_backend_without_leaking_paths(
) {
    let target = AppleMetalTarget::MacOs {
        min_version: "14.0".to_owned(),
        gpu_family: AppleGpuFamily::Apple7,
    };
    let valid_key = "0123456789abcdef".repeat(4);

    // Relative cache_dir rejected.
    let rel = MetalRuntimeConfig::new(
        "metal",
        PathBuf::from("relative/secret-user/cache"),
        valid_key.clone(),
        target.clone(),
    );
    let err = build_metal_runtime_env(&rel).unwrap_err();
    assert_eq!(err, MetalEnvError::InvalidCacheDir);
    assert!(!err.to_string().contains("secret-user"));

    // Parent traversal in cache_dir rejected.
    let trav = MetalRuntimeConfig::new(
        "metal",
        sample_abs_cache_dir().join("..").join("escape"),
        valid_key.clone(),
        target.clone(),
    );
    let err = build_metal_runtime_env(&trav).unwrap_err();
    assert_eq!(err, MetalEnvError::InvalidCacheDir);
    assert!(!err.to_string().contains("escape"));

    // Non-64-hex or uppercase cache_key rejected.
    for bad_key in [
        "".to_owned(),
        "abc123".to_owned(),
        "A".repeat(64),
        "g".repeat(64),
    ] {
        let cfg = MetalRuntimeConfig::new("metal", sample_abs_cache_dir(), bad_key, target.clone());
        assert_eq!(
            build_metal_runtime_env(&cfg).unwrap_err(),
            MetalEnvError::InvalidCacheKey
        );
    }

    // Invalid backend names rejected.
    for bad_backend in ["", "metal backend", "/usr/bin/metal", "metal\n"] {
        let cfg = MetalRuntimeConfig::new(
            bad_backend,
            sample_abs_cache_dir(),
            valid_key.clone(),
            target.clone(),
        );
        let err = build_metal_runtime_env(&cfg).unwrap_err();
        assert_eq!(err, MetalEnvError::InvalidBackendName);
        assert!(!err.to_string().contains("/usr/bin"));
    }
}
