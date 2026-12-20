// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Cross-platform `x86-64` microarchitecture psABI level classifier (`v1`/`v2`/`v3`) and
//! ARM64 `/proc/cpuinfo` required-feature verifier (`U04`, `#424`).
//!
//! Adapted from `iannitram/universal-libs` (`v0.4.0` @
//! `b9766eba18fad132cf24f34225b66f62abd141dc`):
//! - `crates/universal-core/src/cpu_level.rs` (commit
//!   `b27e44b37a2ce7b4a96b179ebc02b47ca4067134`), ported from
//!   `iannitram/ACNH-Universal` `crates/core/src/prepare/{level_rule,level}.rs` @
//!   `b7cc8f74405e32454a227ebd36d80239091b688a` and upstream `Nycolazs/ACNHRecomp`
//!   `runtime/src/{x86_level,library_level}.h` (`5e42bb6`, `bb18f27`, `a5993f9`, `a150deb`; `MIT`).
//! - `crates/android/src/cpu.rs` (commit `0315d5f5a9451b46867888ef4bdf0faef153e678`), ported from
//!   `iannitram/ACNH-Universal` `android/java/io/github/acnhrecomp/Home.java` @
//!   `b7cc8f74405e32454a227ebd36d80239091b688a` (`MIT`).
//!
//! Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! Copyright (c) 2026 ACNHRecomp contributors
//! Copyright (c) 2026 iannitram and universal-libs contributors
//! See `crates/platform-support/licenses/universal-libs-MIT.txt`.

/// Non-`x86_64` host architecture (ARM64 on Android and Apple Silicon Macs, or 32-bit x86).
pub const NOT_X86: u8 = 0;
/// Baseline `x86-64` below `x86-64-v2`.
pub const V1: u8 = 1;
/// `x86-64-v2` (`SSE3`, `SSSE3`, `SSE4.1`, `SSE4.2`, `POPCNT`, `CMPXCHG16B`).
pub const V2: u8 = 2;
/// `x86-64-v3` (`AVX`, `FMA`, `F16C`, `MOVBE`, `AVX2`, `BMI1`, `BMI2`, `LZCNT` on top of `v2`).
pub const V3: u8 = 3;

/// Features added by `x86-64-v3` over `v2`, as `(is_x86_feature_detected! name, display name)`
/// in upstream diagnostic priority order.
pub const V3_FEATURES: [(&str, &str); 8] = [
    ("avx", "AVX"),
    ("fma", "FMA"),
    ("f16c", "F16C"),
    ("movbe", "MOVBE"),
    ("avx2", "AVX2"),
    ("bmi1", "BMI1"),
    ("bmi2", "BMI2"),
    ("lzcnt", "LZCNT"),
];

/// Features added by `x86-64-v2` over baseline `x86-64`, in upstream diagnostic priority order.
pub const V2_FEATURES: [(&str, &str); 6] = [
    ("sse3", "SSE3"),
    ("ssse3", "SSSE3"),
    ("sse4.1", "SSE4.1"),
    ("sse4.2", "SSE4.2"),
    ("popcnt", "POPCNT"),
    ("cmpxchg16b", "CMPXCHG16B"),
];

/// Returns `"x86-64"` for [`V1`], `"x86-64-v2"` for [`V2`], `"x86-64-v3"` for [`V3`], and `""`
/// for [`NOT_X86`] or unknown values.
#[must_use]
pub const fn level_name(level: u8) -> &'static str {
    match level {
        V1 => "x86-64",
        V2 => "x86-64-v2",
        V3 => "x86-64-v3",
        _ => "",
    }
}

/// Returns the display name of the first feature required by `level` that `has` reports absent
/// (`V3_FEATURES` checked first, then `V2_FEATURES`), or `None` when all required features are
/// present or `level < V2`.
pub fn first_missing(level: u8, has: impl Fn(&str) -> bool) -> Option<&'static str> {
    if level >= V3 {
        if let Some((_, name)) = V3_FEATURES.iter().find(|(feature, _)| !has(feature)) {
            return Some(name);
        }
    }
    if level >= V2 {
        if let Some((_, name)) = V2_FEATURES.iter().find(|(feature, _)| !has(feature)) {
            return Some(name);
        }
    }
    None
}

/// Resolves an `x86-64` level from precomputed `(has_v3, has_v2)` booleans.
#[must_use]
pub const fn detect_level(has_v3: bool, has_v2: bool) -> u8 {
    if has_v3 && has_v2 {
        V3
    } else if has_v2 {
        V2
    } else {
        V1
    }
}

/// Computes the `x86-64` psABI level ([`V1`], [`V2`], or [`V3`]) of a CPU described by `has`.
pub fn level_of(has: impl Fn(&str) -> bool) -> u8 {
    detect_level(
        first_missing(V3, &has).is_none(),
        first_missing(V2, &has).is_none(),
    )
}

/// Reports whether the running host CPU supports `feature` (`is_x86_feature_detected!` token).
///
/// Always returns `false` on non-`x86_64` builds or for unrecognized feature names.
#[must_use]
pub fn host_has(feature: &str) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        match feature {
            "avx" => std::arch::is_x86_feature_detected!("avx"),
            "fma" => std::arch::is_x86_feature_detected!("fma"),
            "f16c" => std::arch::is_x86_feature_detected!("f16c"),
            "movbe" => std::arch::is_x86_feature_detected!("movbe"),
            "avx2" => std::arch::is_x86_feature_detected!("avx2"),
            "bmi1" => std::arch::is_x86_feature_detected!("bmi1"),
            "bmi2" => std::arch::is_x86_feature_detected!("bmi2"),
            "lzcnt" => std::arch::is_x86_feature_detected!("lzcnt"),
            "sse3" => std::arch::is_x86_feature_detected!("sse3"),
            "ssse3" => std::arch::is_x86_feature_detected!("ssse3"),
            "sse4.1" => std::arch::is_x86_feature_detected!("sse4.1"),
            "sse4.2" => std::arch::is_x86_feature_detected!("sse4.2"),
            "popcnt" => std::arch::is_x86_feature_detected!("popcnt"),
            "cmpxchg16b" => std::arch::is_x86_feature_detected!("cmpxchg16b"),
            _ => false,
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = feature;
        false
    }
}

/// Returns the first feature required by `level` missing on the current host CPU, or `None` when
/// satisfied, `level < V2`, or on non-`x86_64` builds.
#[must_use]
pub fn missing(level: u8) -> Option<&'static str> {
    if cfg!(target_arch = "x86_64") {
        first_missing(level, host_has)
    } else {
        None
    }
}

/// Returns the running host CPU's `x86-64` level ([`V1`]..=[`V3`]), or [`NOT_X86`] on non-`x86_64`
/// targets, cached once per process.
#[must_use]
pub fn host_level() -> u8 {
    if cfg!(target_arch = "x86_64") {
        static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
        *LEVEL.get_or_init(|| level_of(host_has))
    } else {
        NOT_X86
    }
}

/// Selects the native codegen target level for a host at `host`: [`V3`] on `v3` or [`NOT_X86`],
/// and [`V2`] otherwise.
#[must_use]
pub const fn build_level(host: u8) -> u8 {
    if host == NOT_X86 || host >= V3 {
        V3
    } else {
        V2
    }
}

/// Formats the canonical refusal diagnostic when a binary built for `built` cannot execute on a
/// CPU at `host` with feature predicate `has`.
///
/// Returns `None` when `host == NOT_X86` or `built <= host`.
pub fn level_problem(built: u8, host: u8, has: impl Fn(&str) -> bool) -> Option<String> {
    if host == NOT_X86 || built <= host {
        return None;
    }
    let lack = first_missing(built, has).unwrap_or_else(|| level_name(built));
    Some(format!(
        "cpu: the library is built for {}, this processor lacks {}",
        level_name(built),
        lack
    ))
}

/// Evaluates [`level_problem`] against the running host CPU.
#[must_use]
pub fn host_problem(built: u8) -> Option<String> {
    level_problem(built, host_level(), host_has)
}

/// Kernel `/proc/cpuinfo` `Features` token required for ARMv8.1-A+ LSE atomic instructions on
/// Android ARM64 devices.
pub const ARMV8_1_REQUIRED: &[&str] = &["atomics"];

/// Parses `/proc/cpuinfo` text and returns the first feature in `required` missing from the first
/// 64-bit ARM (`asimd`) `Features` line, or `None` when all required features are present or the
/// input does not describe a 64-bit ARM processor.
#[must_use]
pub fn arm64_cpu_missing<'a>(cpuinfo: &str, required: &[&'a str]) -> Option<&'a str> {
    let line = cpuinfo.lines().find(|l| l.starts_with("Features"))?;
    let list = line.split_once(':').map_or(line, |(_, rest)| rest);
    let have: Vec<&str> = list.split_whitespace().collect();
    if !have.contains(&"asimd") {
        return None;
    }
    required.iter().copied().find(|f| !have.contains(f))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpu_without(lacking: &'static [&'static str]) -> impl Fn(&str) -> bool {
        move |feature| !lacking.contains(&feature)
    }

    fn v2_cpu(feature: &str) -> bool {
        V2_FEATURES.iter().any(|(name, _)| *name == feature)
    }

    #[test]
    fn x86_level_detection_and_diagnostics_match_upstream() {
        assert_eq!(level_name(NOT_X86), "");
        assert_eq!(level_name(V1), "x86-64");
        assert_eq!(level_name(V2), "x86-64-v2");
        assert_eq!(level_name(V3), "x86-64-v3");
        assert_eq!(level_of(cpu_without(&[])), V3);
        assert_eq!(level_of(v2_cpu), V2);
        assert_eq!(level_of(cpu_without(&["ssse3"])), V1);
        assert_eq!(build_level(V3), V3);
        assert_eq!(build_level(V2), V2);
        assert_eq!(build_level(V1), V2);
        assert_eq!(build_level(NOT_X86), V3);
        assert_eq!(
            level_problem(V3, V2, cpu_without(&["avx2"])).as_deref(),
            Some("cpu: the library is built for x86-64-v3, this processor lacks AVX2")
        );
        assert_eq!(level_problem(V3, NOT_X86, |_| false), None);
        assert!(!host_has("not-a-feature"));
    }

    #[test]
    fn arm64_cpuinfo_checks_asimd_and_lse_atomics() {
        let v8_0 = "processor\t: 0\nFeatures\t: fp asimd aes pmull sha1 sha2 crc32 cpuid\n";
        let v8_2 = "processor\t: 0\nFeatures\t: fp asimd aes crc32 atomics asimdhp lrcpc\n";
        let x86 = "processor\t: 0\nflags\t\t: fpu sse sse2 avx2\n";
        assert_eq!(arm64_cpu_missing(v8_0, ARMV8_1_REQUIRED), Some("atomics"));
        assert_eq!(arm64_cpu_missing(v8_2, ARMV8_1_REQUIRED), None);
        assert_eq!(arm64_cpu_missing(x86, ARMV8_1_REQUIRED), None);
    }
}
