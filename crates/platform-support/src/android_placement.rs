// SPDX-License-Identifier: MIT
//! Android big.LITTLE / prime-core thread placement helpers.
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0`
//! (`b9766eba18fad132cf24f34225b66f62abd141dc`),
//! `crates/android/src/placement.rs`
//! (commit `e2724c0dbbc0d0e09f7b687751c401389c3fddeb`, lineage
//! `iannitram/ACNH-Universal` @ `5d403cb8482ff1f558d18790abf856a815b4292d`,
//! MIT).
//!
//! Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! Copyright (c) 2026 ACNHRecomp contributors
//! Copyright (c) 2026 iannitram and universal-libs contributors

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fs;
use std::path::Path;

/// Number of frames between periodic affinity re-application passes.
pub const REAPPLY_EVERY_FRAMES: u32 = 60;

/// Logical thread role used when selecting CPU clusters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// Presentation / render-submit thread pinned to the fastest cluster.
    Present,
    /// Primary game simulation thread (middle cluster on 3+ tier SoCs, top cluster otherwise).
    GameMain,
}

/// Reads `cpu<N>/cpufreq/cpuinfo_max_freq` entries under `sys_cpu`.
///
/// The returned vector has length `max_cpu_index + 1` (or empty if no `cpu<N>`
/// directories are present or `sys_cpu` cannot be read). Missing or unparseable
/// frequency files yield `None`.
pub fn read_max_freqs(sys_cpu: &Path) -> Vec<Option<u64>> {
    let Ok(entries) = fs::read_dir(sys_cpu) else {
        return Vec::new();
    };
    let count = entries
        .filter_map(Result::ok)
        .filter_map(|entry| cpu_number(&entry.file_name().to_string_lossy()))
        .max()
        .map_or(0, |highest| highest + 1);
    (0..count)
        .map(|cpu| {
            let file = sys_cpu.join(format!("cpu{cpu}/cpufreq/cpuinfo_max_freq"));
            fs::read_to_string(file).ok()?.trim().parse().ok()
        })
        .collect()
}

/// Parses a Linux CPU directory name (`"cpu0"`, `"cpu7"`, ...) into its index.
///
/// Returns `None` for non-numeric entries such as `"cpufreq"` or `"cpuidle"`.
pub fn cpu_number(name: &str) -> Option<usize> {
    let digits = name.strip_prefix("cpu")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Replaces unknown (`None`) max-frequency readings with the slowest known
/// frequency (or `0` if every entry is `None`).
pub fn fill_unknown_as_little(reads: &[Option<u64>]) -> Vec<u64> {
    let slowest = reads.iter().flatten().copied().min().unwrap_or(0);
    reads.iter().map(|r| r.unwrap_or(slowest)).collect()
}

/// Maps each CPU's max frequency into a zero-based cluster rank ordered from
/// slowest (`0`) to fastest (`cluster_count - 1`).
pub fn clusters_from_max_freqs(max_freqs: &[u64]) -> Vec<usize> {
    let mut distinct = max_freqs.to_vec();
    distinct.sort_unstable();
    distinct.dedup();
    max_freqs
        .iter()
        .map(|f| distinct.partition_point(|d| d < f))
        .collect()
}

fn cluster_count(cluster_of: &[usize]) -> usize {
    cluster_of.iter().max().map_or(0, |top| top + 1)
}

/// Returns the sorted CPU indices suitable for `role` given per-CPU cluster
/// ranks from [`clusters_from_max_freqs`].
///
/// - On uniform (1-cluster) topologies, all CPUs are returned for every role.
/// - [`Role::Present`] selects the fastest (top) cluster.
/// - [`Role::GameMain`] selects intermediate cluster(s) on 3+ tier topologies
///   to avoid contending with [`Role::Present`], or the top cluster on 2-tier
///   topologies.
pub fn cpus_for_role(role: Role, cluster_of: &[usize]) -> Vec<usize> {
    let clusters = cluster_count(cluster_of);
    let top = clusters.saturating_sub(1);
    let wanted = |cluster: usize| match role {
        _ if clusters <= 1 => true,
        Role::Present => cluster == top,
        Role::GameMain if clusters > 2 => cluster > 0 && cluster < top,
        Role::GameMain => cluster == top,
    };
    (0..cluster_of.len())
        .filter(|&cpu| wanted(cluster_of[cpu]))
        .collect()
}

/// Returns fallback CPU indices excluding the slowest efficiency cluster when
/// multiple clusters exist (or all CPUs on a uniform 1-cluster topology).
pub fn fallback_cpus(cluster_of: &[usize]) -> Vec<usize> {
    let one = cluster_count(cluster_of) <= 1;
    (0..cluster_of.len())
        .filter(|&cpu| one || cluster_of[cpu] > 0)
        .collect()
}

/// Returns the 1-indexed field `n` from a Linux `/proc/<pid>/stat` line.
///
/// Properly preserves spaces and nested parentheses inside the `(comm)` field
/// (field 2) by locating the first `(` and the last `)`.
pub fn stat_field(stat: &str, n: usize) -> Option<&str> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    if close < open {
        return None;
    }
    match n {
        0 => None,
        1 => Some(stat[..open].trim()),
        2 => Some(&stat[open + 1..close]),
        _ => stat[close + 1..].split_whitespace().nth(n - 3),
    }
}

/// Returns the processor index (`processor`, field 39) on which a thread was
/// last scheduled according to `/proc/<pid>/stat`.
pub fn last_cpu_from_stat(stat: &str) -> Option<u32> {
    stat_field(stat, 39)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_scratch_dir(label: &str) -> std::path::PathBuf {
        let base = fs::canonicalize(std::env::temp_dir()).expect("canonical temp dir");
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let dir = base.join(format!("oot-placement-{label}-{stamp}"));
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    #[test]
    fn cpu_number_parses_only_numeric_cpu_dirs() {
        assert_eq!(cpu_number("cpu0"), Some(0));
        assert_eq!(cpu_number("cpu12"), Some(12));
        assert_eq!(cpu_number("cpu"), None);
        assert_eq!(cpu_number("cpufreq"), None);
        assert_eq!(cpu_number("cpuidle"), None);
        assert_eq!(cpu_number("cpu0a"), None);
        assert_eq!(cpu_number("core0"), None);
    }

    #[test]
    fn read_max_freqs_and_cluster_selection_work_on_three_tier_soc() {
        let dir = unique_scratch_dir("three-tier");
        let freqs = [
            Some("1800000\n"),
            Some("1800000\n"),
            Some("2400000\n"),
            None,
            Some("3200000\n"),
        ];
        for (idx, freq) in freqs.iter().enumerate() {
            let cpu_dir = dir.join(format!("cpu{idx}/cpufreq"));
            fs::create_dir_all(&cpu_dir).expect("create cpu dir");
            if let Some(val) = freq {
                fs::write(cpu_dir.join("cpuinfo_max_freq"), val).expect("write freq");
            }
        }
        fs::create_dir_all(dir.join("cpufreq")).expect("create non-cpu dir");

        let raw = read_max_freqs(&dir);
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(
            raw,
            vec![
                Some(1_800_000),
                Some(1_800_000),
                Some(2_400_000),
                None,
                Some(3_200_000),
            ]
        );
        let filled = fill_unknown_as_little(&raw);
        assert_eq!(
            filled,
            vec![1_800_000, 1_800_000, 2_400_000, 1_800_000, 3_200_000]
        );
        let clusters = clusters_from_max_freqs(&filled);
        assert_eq!(clusters, vec![0, 0, 1, 0, 2]);
        assert_eq!(cpus_for_role(Role::Present, &clusters), vec![4]);
        assert_eq!(cpus_for_role(Role::GameMain, &clusters), vec![2]);
        assert_eq!(fallback_cpus(&clusters), vec![2, 4]);
    }

    #[test]
    fn two_tier_and_uniform_topologies() {
        let two_tier = clusters_from_max_freqs(&[1_800_000, 1_800_000, 2_900_000, 2_900_000]);
        assert_eq!(two_tier, vec![0, 0, 1, 1]);
        assert_eq!(cpus_for_role(Role::Present, &two_tier), vec![2, 3]);
        assert_eq!(cpus_for_role(Role::GameMain, &two_tier), vec![2, 3]);
        assert_eq!(fallback_cpus(&two_tier), vec![2, 3]);

        let uniform = clusters_from_max_freqs(&[2_000_000, 2_000_000]);
        assert_eq!(uniform, vec![0, 0]);
        assert_eq!(cpus_for_role(Role::Present, &uniform), vec![0, 1]);
        assert_eq!(cpus_for_role(Role::GameMain, &uniform), vec![0, 1]);
        assert_eq!(fallback_cpus(&uniform), vec![0, 1]);

        assert!(fill_unknown_as_little(&[None, None]) == vec![0, 0]);
    }

    #[test]
    fn stat_field_and_last_cpu_handle_spaces_and_parens_in_comm() {
        let mut fields = vec!["0"; 39];
        fields[0] = "1234";
        fields[1] = "(game (main) thread)";
        fields[2] = "R";
        fields[38] = "7";
        let stat = fields.join(" ");

        assert_eq!(stat_field(&stat, 0), None);
        assert_eq!(stat_field(&stat, 1), Some("1234"));
        assert_eq!(stat_field(&stat, 2), Some("game (main) thread"));
        assert_eq!(stat_field(&stat, 3), Some("R"));
        assert_eq!(last_cpu_from_stat(&stat), Some(7));
        assert_eq!(last_cpu_from_stat("broken line"), None);
    }
}
