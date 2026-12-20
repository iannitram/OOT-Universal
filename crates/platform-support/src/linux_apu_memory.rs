//! Linux AMD APU unified-VRAM preflight memory accounting.
//!
//! Adapted from `pixl27/ProjectReLink` (`hos_main.c`, commit
//! `aef56ca7ff1061f6dad7001f099a246d331dba7e`, GPL-3.0). On Linux, swap space
//! does not keep a low-RAM system responsive, so the preflight check warns
//! below [`LOW_MEMORY_FLOOR_MIB`] (10 GiB) of physical memory. AMD APUs
//! (`vendor == 0x1002` with `AMDGPU_IDS_FLAGS_FUSION`) reserve part of system
//! RAM as a UMA frame buffer reported in sysfs `mem_info_vram_total`; only
//! those unified-memory reservations are added to system RAM when evaluating
//! the floor. Discrete GPUs, non-AMD devices, and unreadable or malformed sysfs
//! entries contribute zero.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fs;
use std::path::Path;

/// Minimum physical memory floor (10 GiB, in MiB) before warning on Linux.
pub const LOW_MEMORY_FLOOR_MIB: u64 = 10_240;

/// PCI vendor ID for AMD (`0x1002`).
pub const AMD_PCI_VENDOR_ID: u32 = 0x1002;

/// One DRM render node candidate inspected for unified APU VRAM accounting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrmRenderNodeMemory {
    /// PCI vendor ID read from `device/vendor` (hex).
    pub vendor_id: u32,
    /// Dedicated/carved VRAM reported by `device/mem_info_vram_total` in MiB.
    pub vram_total_mib: u64,
    /// Whether the kernel reported `AMDGPU_IDS_FLAGS_FUSION` (APU/fusion).
    pub is_apu_fusion: bool,
}

/// Outcome of evaluating Linux preflight memory against [`LOW_MEMORY_FLOOR_MIB`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryPreflightReport {
    /// System RAM reported by the OS in MiB.
    pub system_ram_mib: u64,
    /// Swap space reported by the OS in MiB (logged only; never hides low RAM).
    pub swap_mib: u64,
    /// Unified AMD APU VRAM counted toward the floor in MiB.
    pub counted_apu_vram_mib: u64,
    /// Total effective memory (`system_ram_mib + counted_apu_vram_mib`, saturating).
    pub effective_ram_mib: u64,
    /// Whether `effective_ram_mib` is strictly below [`LOW_MEMORY_FLOOR_MIB`].
    pub below_floor: bool,
    /// Human-readable diagnostic notice when `below_floor` is `true`, otherwise `None`.
    pub notice: Option<String>,
}

/// Returns the largest AMD APU unified VRAM carve-out (in MiB) across `nodes`.
///
/// Only entries with `vendor_id == AMD_PCI_VENDOR_ID` and `is_apu_fusion == true`
/// are eligible. Discrete GPUs and non-AMD vendors always contribute `0`.
pub fn max_amd_apu_vram_mib(nodes: &[DrmRenderNodeMemory]) -> u64 {
    nodes
        .iter()
        .filter(|n| n.vendor_id == AMD_PCI_VENDOR_ID && n.is_apu_fusion)
        .map(|n| n.vram_total_mib)
        .max()
        .unwrap_or(0)
}

/// Parses a trimmed integer from sysfs text in the given radix (`10` or `16`).
///
/// Accepts an optional `0x`/`0X` prefix when `radix == 16`. Returns `None` for
/// empty, malformed, or overflowing inputs.
pub fn parse_sysfs_u64(raw: &str, radix: u32) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let digits = if radix == 16 {
        trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
            .unwrap_or(trimmed)
    } else {
        trimmed
    };
    if digits.is_empty() {
        return None;
    }
    u64::from_str_radix(digits, radix).ok()
}

/// Evaluates Linux `renderD*` sysfs entries under `sysfs_drm_dir` using a caller
/// supplied fusion probe.
///
/// `is_fusion(node_name)` is invoked only for AMD `renderD*` nodes with a
/// readable `mem_info_vram_total` > 0. Unreadable or malformed files are
/// ignored without returning host paths.
pub fn scan_amd_apu_vram_mib<F>(sysfs_drm_dir: &Path, mut is_fusion: F) -> u64
where
    F: FnMut(&str) -> bool,
{
    let Ok(entries) = fs::read_dir(sysfs_drm_dir) else {
        return 0;
    };
    let mut best = 0u64;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(node) = name.to_str() else {
            continue;
        };
        if !node.starts_with("renderD") {
            continue;
        }
        let dev_dir = entry.path().join("device");
        let Some(vendor_text) = fs::read_to_string(dev_dir.join("vendor")).ok() else {
            continue;
        };
        let Some(vendor_id) = parse_sysfs_u64(&vendor_text, 16) else {
            continue;
        };
        if vendor_id != u64::from(AMD_PCI_VENDOR_ID) {
            continue;
        }
        let Some(vram_text) = fs::read_to_string(dev_dir.join("mem_info_vram_total")).ok() else {
            continue;
        };
        let Some(vram_bytes) = parse_sysfs_u64(&vram_text, 10) else {
            continue;
        };
        let vram_mib = vram_bytes >> 20;
        if vram_mib > best && is_fusion(node) {
            best = vram_mib;
        }
    }
    best
}

/// Evaluates system RAM, swap, and DRM render nodes against [`LOW_MEMORY_FLOOR_MIB`].
///
/// Swap is reported in diagnostic text but never suppresses the warning.
/// Startup continues even when `below_floor` is `true`.
pub fn evaluate_linux_memory(
    system_ram_mib: u64,
    swap_mib: u64,
    nodes: &[DrmRenderNodeMemory],
) -> MemoryPreflightReport {
    let counted_apu_vram_mib = max_amd_apu_vram_mib(nodes);
    let effective_ram_mib = system_ram_mib.saturating_add(counted_apu_vram_mib);
    let below_floor = effective_ram_mib < LOW_MEMORY_FLOOR_MIB;
    let notice = if below_floor {
        let ram_gib = system_ram_mib as f64 / 1024.0;
        let swap_gib = swap_mib as f64 / 1024.0;
        let floor_gib = LOW_MEMORY_FLOOR_MIB / 1024;
        if counted_apu_vram_mib > 0 {
            let vram_gib = counted_apu_vram_mib as f64 / 1024.0;
            Some(format!(
                "This system has {ram_gib:.1} GiB of RAM, {vram_gib:.1} GiB of unified GPU memory \
                 that the GPU keeps for itself (counted), and {swap_gib:.1} GiB of swap, which is \
                 below the {floor_gib} GiB minimum floor. Heavy paging can make the system \
                 unresponsive, and swap is not a replacement for RAM. Startup continues anyway."
            ))
        } else {
            Some(format!(
                "This system has {ram_gib:.1} GiB of RAM and {swap_gib:.1} GiB of swap, which is \
                 below the {floor_gib} GiB minimum floor. Heavy paging can make the system \
                 unresponsive, and swap is not a replacement for RAM. Startup continues anyway."
            ))
        }
    } else {
        None
    };

    MemoryPreflightReport {
        system_ram_mib,
        swap_mib,
        counted_apu_vram_mib,
        effective_ram_mib,
        below_floor,
        notice,
    }
}

/// Formats a concise redacted log line summarizing a [`MemoryPreflightReport`].
pub fn format_memory_log_line(report: &MemoryPreflightReport) -> String {
    if report.counted_apu_vram_mib > 0 {
        format!(
            "boot: {} MB of memory, {} MB of swap, {} MB the GPU keeps for itself (counted)",
            report.system_ram_mib, report.swap_mib, report.counted_apu_vram_mib
        )
    } else {
        format!(
            "boot: {} MB of memory, {} MB of swap",
            report.system_ram_mib, report.swap_mib
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "oot_linux_apu_{tag}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn swap_never_hides_low_ram_matrix() {
        let cases = [
            (7_639, 32_767, true),
            (8_192, 0, true),
            (8_192, 2_047, true),
            (8_192, 2_048, true),
            (10_239, 0, true),
            (10_239, 32_768, true),
            (10_240, 0, false),
            (16_384, 0, false),
            (98_304, 32_768, false),
        ];
        for (ram_mib, swap_mib, want_warn) in cases {
            let report = evaluate_linux_memory(ram_mib, swap_mib, &[]);
            assert_eq!(
                report.below_floor, want_warn,
                "ram={ram_mib} swap={swap_mib}"
            );
            assert_eq!(report.notice.is_some(), want_warn);
            if let Some(msg) = &report.notice {
                assert!(msg.contains("unresponsive"));
                assert!(msg.contains("not a replacement for RAM"));
                assert!(msg.contains("continues anyway"));
                assert!(!msg.contains("keeps for itself"));
            }
        }
    }

    #[test]
    fn apu_fusion_accounting_matrix() {
        let cases: &[(&str, &[DrmRenderNodeMemory], u64, bool)] = &[
            ("no_nodes", &[], 0, true),
            (
                "bc250_8gib_apu",
                &[DrmRenderNodeMemory {
                    vendor_id: 0x1002,
                    vram_total_mib: 8_192,
                    is_apu_fusion: true,
                }],
                8_192,
                false,
            ),
            (
                "exact_floor_apu",
                &[DrmRenderNodeMemory {
                    vendor_id: 0x1002,
                    vram_total_mib: 2_601,
                    is_apu_fusion: true,
                }],
                2_601,
                false,
            ),
            (
                "one_mib_below_floor_apu",
                &[DrmRenderNodeMemory {
                    vendor_id: 0x1002,
                    vram_total_mib: 2_600,
                    is_apu_fusion: true,
                }],
                2_600,
                true,
            ),
            (
                "small_512_apu",
                &[DrmRenderNodeMemory {
                    vendor_id: 0x1002,
                    vram_total_mib: 512,
                    is_apu_fusion: true,
                }],
                512,
                true,
            ),
            (
                "discrete_amd_16gib",
                &[DrmRenderNodeMemory {
                    vendor_id: 0x1002,
                    vram_total_mib: 16_384,
                    is_apu_fusion: false,
                }],
                0,
                true,
            ),
            (
                "non_amd_vendor",
                &[DrmRenderNodeMemory {
                    vendor_id: 0x10de,
                    vram_total_mib: 16_384,
                    is_apu_fusion: true,
                }],
                0,
                true,
            ),
            (
                "small_apu_plus_discrete_16gib",
                &[
                    DrmRenderNodeMemory {
                        vendor_id: 0x1002,
                        vram_total_mib: 512,
                        is_apu_fusion: true,
                    },
                    DrmRenderNodeMemory {
                        vendor_id: 0x1002,
                        vram_total_mib: 16_384,
                        is_apu_fusion: false,
                    },
                ],
                512,
                true,
            ),
        ];
        for (name, nodes, want_gpu, want_warn) in cases {
            let report = evaluate_linux_memory(7_639, 0, nodes);
            assert_eq!(report.counted_apu_vram_mib, *want_gpu, "{name}");
            assert_eq!(report.below_floor, *want_warn, "{name}");
            if *want_warn && *want_gpu > 0 {
                let msg = report.notice.as_deref().unwrap_or("");
                assert!(msg.contains("keeps for itself"), "{name}: {msg}");
                assert!(msg.contains("7.5 GiB"), "{name}: {msg}");
            }
        }
    }

    #[test]
    fn sysfs_scan_ignores_malformed_and_non_amd_nodes() {
        let dir = temp_dir("sysfs");
        let good = dir.join("renderD128/device");
        let disc = dir.join("renderD129/device");
        let bad = dir.join("renderD130/device");
        let other = dir.join("renderD131/device");
        for p in [&good, &disc, &bad, &other] {
            fs::create_dir_all(p).expect("mkdir");
        }
        fs::write(good.join("vendor"), "0x1002\n").expect("write");
        fs::write(
            good.join("mem_info_vram_total"),
            format!("{}\n", 4_096u64 << 20),
        )
        .expect("write");
        fs::write(disc.join("vendor"), "0x1002\n").expect("write");
        fs::write(
            disc.join("mem_info_vram_total"),
            format!("{}\n", 16_384u64 << 20),
        )
        .expect("write");
        fs::write(bad.join("vendor"), "0x1002\n").expect("write");
        fs::write(bad.join("mem_info_vram_total"), "not-a-number\n").expect("write");
        fs::write(other.join("vendor"), "0x10de\n").expect("write");
        fs::write(
            other.join("mem_info_vram_total"),
            format!("{}\n", 24_576u64 << 20),
        )
        .expect("write");

        let vram = scan_amd_apu_vram_mib(&dir, |node| node == "renderD128");
        assert_eq!(vram, 4_096);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sysfs_scan_missing_dir_returns_zero() {
        let missing = Path::new("/nonexistent/oot-test-drm-dir");
        assert_eq!(scan_amd_apu_vram_mib(missing, |_| true), 0);
    }

    #[test]
    fn log_line_mentions_counted_gpu_only_when_nonzero() {
        let plain = evaluate_linux_memory(16_384, 2_048, &[]);
        assert_eq!(
            format_memory_log_line(&plain),
            "boot: 16384 MB of memory, 2048 MB of swap"
        );
        let apu = evaluate_linux_memory(
            7_639,
            0,
            &[DrmRenderNodeMemory {
                vendor_id: 0x1002,
                vram_total_mib: 8_192,
                is_apu_fusion: true,
            }],
        );
        assert_eq!(
            format_memory_log_line(&apu),
            "boot: 7639 MB of memory, 0 MB of swap, 8192 MB the GPU keeps for itself (counted)"
        );
    }

    #[test]
    fn parse_sysfs_u64_edge_cases() {
        assert_eq!(parse_sysfs_u64("0x1002\n", 16), Some(0x1002));
        assert_eq!(parse_sysfs_u64("0X1002", 16), Some(0x1002));
        assert_eq!(parse_sysfs_u64("1002", 16), Some(0x1002));
        assert_eq!(parse_sysfs_u64("  8589934592\n", 10), Some(8_589_934_592));
        assert_eq!(parse_sysfs_u64("", 10), None);
        assert_eq!(parse_sysfs_u64("0x", 16), None);
        assert_eq!(parse_sysfs_u64("abc", 10), None);
    }
}
