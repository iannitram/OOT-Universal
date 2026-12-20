// SPDX-License-Identifier: MIT
// Adapted from:
//   - enjoyerofslop/droidplay-core (commit 5dd44f1ac221c082858aab8dd2ffbd2646420a88)
//     Copyright (c) 2026 enjoyerofslop, DeathKhan, and droidplay-core contributors.
//     Copyright (c) 2026 seedds
//     Files: dm/android/img_evict.h, dm/android/gfx_vk_evict.inc, dm/tools/tests/test_img_evict.py
//! Bounded Vulkan transient/attachment image memory budget planner and eviction policy.
//!
//! Designed for mobile and integrated GPUs where unbounded cached images can trigger OOM kills.
//! Tracks live bytes, applies low-watermark hysteresis (`90%`), excludes GPU-written and
//! texture-pool-by-ID images from budget eviction, and picks least-recently-used clean
//! candidates first.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Default idle eviction age for clean images (in presents without lookup).
pub const EV_AGE: u64 = 600;
/// Default idle eviction age for overwritten shared/aliased images.
pub const EV_ALIAS_AGE: u64 = 30;
/// Default eviction scan cadence (every N presents) when under budget.
pub const EV_EVERY: u64 = 30;
/// Accelerated eviction scan cadence (every N presents) while over budget.
pub const EV_EVERY_PRESSED: u64 = 10;
/// Reduced eviction age for clean images while over the byte budget.
pub const EV_BUDGET_AGE: u64 = 60;
/// Low-watermark target percentage when freeing memory to relieve budget pressure.
pub const IE_BUDGET_LOW_PCT: u64 = 90;

/// Computes the target live byte count when relieving memory pressure.
///
/// Returns `None` when `budget_bytes == 0` (disabled) or `live_bytes <= budget_bytes`
/// (within budget). Otherwise returns `budget_bytes / 100 * IE_BUDGET_LOW_PCT`.
#[must_use]
pub const fn budget_target(live_bytes: u64, budget_bytes: u64) -> Option<u64> {
    if budget_bytes == 0 || live_bytes <= budget_bytes {
        return None;
    }
    Some((budget_bytes / 100).saturating_mul(IE_BUDGET_LOW_PCT))
}

/// Returns the scan interval in presents for the current budget pressure state.
#[must_use]
pub const fn scan_interval_presents(live_bytes: u64, budget_bytes: u64) -> u64 {
    if budget_target(live_bytes, budget_bytes).is_some() {
        EV_EVERY_PRESSED
    } else {
        EV_EVERY
    }
}

/// Returns the clean-image idle age threshold (in presents) for the current budget state.
#[must_use]
pub const fn clean_evict_age(live_bytes: u64, budget_bytes: u64) -> u64 {
    if budget_target(live_bytes, budget_bytes).is_some() {
        EV_BUDGET_AGE
    } else {
        EV_AGE
    }
}

/// Metadata describing a cached Vulkan image considered during eviction scanning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageEntry {
    /// Caller-assigned opaque identifier for the cached image.
    pub id: u64,
    /// Estimated resident memory footprint in bytes.
    pub bytes: u64,
    /// Monotonic present counter of the most recent lookup.
    pub last_present: u64,
    /// Whether the image has been written by the GPU (never evicted for byte budget).
    pub gpu_written: bool,
    /// Whether the image is bound in a texture pool by numeric ID (never evicted for budget).
    pub pool_referenced: bool,
    /// Whether the image aliases an overwritten backing region.
    pub aliased: bool,
}

impl ImageEntry {
    /// Returns `true` if this image may be evicted to satisfy the byte budget.
    #[must_use]
    pub const fn is_budget_evictable(&self) -> bool {
        !self.gpu_written && !self.pool_referenced
    }

    /// Returns `true` if the image has been idle for at least `min_age` presents at `now_present`.
    #[must_use]
    pub const fn is_idle(&self, now_present: u64, min_age: u64) -> bool {
        now_present.saturating_sub(self.last_present) >= min_age
    }
}

/// Selects least-recently-used evictable image IDs until at least `need_bytes` are freed.
///
/// Images that are `gpu_written` or `pool_referenced` are skipped. Candidates are sorted by
/// `last_present` ascending (with `id` ascending as a deterministic tie-breaker).
#[must_use]
pub fn pick_evictions(entries: &[ImageEntry], need_bytes: u64) -> Vec<u64> {
    if need_bytes == 0 || entries.is_empty() {
        return Vec::new();
    }

    let mut cands: Vec<ImageEntry> = entries
        .iter()
        .copied()
        .filter(ImageEntry::is_budget_evictable)
        .collect();
    cands.sort_by_key(|e| (e.last_present, e.id));

    let mut freed = 0u64;
    let mut picked = Vec::new();
    for entry in cands {
        if freed >= need_bytes {
            break;
        }
        freed = freed.saturating_add(entry.bytes);
        picked.push(entry.id);
    }
    picked
}

/// Plans a full eviction pass at `now_present` for the given `entries` and `budget_bytes`.
///
/// Returns `(evicted_ids, projected_live_bytes)` combining:
/// 1. Aliased images idle for at least [`EV_ALIAS_AGE`] presents.
/// 2. Clean evictable images idle for at least `clean_evict_age(live_bytes, budget_bytes)`.
/// 3. Additional LRU clean evictable images if still above the 90% low-watermark target.
#[must_use]
pub fn plan_eviction_pass(
    entries: &[ImageEntry],
    now_present: u64,
    budget_bytes: u64,
) -> (Vec<u64>, u64) {
    let live_bytes = entries
        .iter()
        .fold(0u64, |acc, e| acc.saturating_add(e.bytes));
    let min_clean_age = clean_evict_age(live_bytes, budget_bytes);
    let target = budget_target(live_bytes, budget_bytes);

    let mut evicted = Vec::new();
    let mut remaining = Vec::with_capacity(entries.len());
    let mut projected = live_bytes;

    for entry in entries.iter().copied() {
        let alias_expired = entry.aliased && entry.is_idle(now_present, EV_ALIAS_AGE);
        let clean_expired =
            entry.is_budget_evictable() && entry.is_idle(now_present, min_clean_age);
        if alias_expired || clean_expired {
            evicted.push(entry.id);
            projected = projected.saturating_sub(entry.bytes);
        } else {
            remaining.push(entry);
        }
    }

    if let Some(target_bytes) = target {
        if projected > target_bytes {
            let need = projected - target_bytes;
            let extra = pick_evictions(&remaining, need);
            for id in extra {
                if let Some(pos) = remaining.iter().position(|e| e.id == id) {
                    projected = projected.saturating_sub(remaining[pos].bytes);
                }
                evicted.push(id);
            }
        }
    }

    (evicted, projected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(id: u64, bytes: u64, last_present: u64) -> ImageEntry {
        ImageEntry {
            id,
            bytes,
            last_present,
            gpu_written: false,
            pool_referenced: false,
            aliased: false,
        }
    }

    #[test]
    fn budget_target_applies_low_watermark_hysteresis() {
        // Disabled budget or under/at budget returns None.
        assert_eq!(budget_target(1000, 0), None);
        assert_eq!(budget_target(900, 1000), None);
        assert_eq!(budget_target(1000, 1000), None);

        // Over budget targets 90% of budget.
        assert_eq!(budget_target(1001, 1000), Some(900));
        assert_eq!(budget_target(2500, 2000), Some(1800));
    }

    #[test]
    fn pressure_shortens_scan_interval_and_clean_age() {
        assert_eq!(scan_interval_presents(500, 1000), EV_EVERY);
        assert_eq!(scan_interval_presents(1001, 1000), EV_EVERY_PRESSED);
        assert_eq!(clean_evict_age(500, 1000), EV_AGE);
        assert_eq!(clean_evict_age(1001, 1000), EV_BUDGET_AGE);
    }

    #[test]
    fn pick_evictions_selects_lru_and_skips_protected_images() {
        let mut protected_gpu = img(1, 500, 1);
        protected_gpu.gpu_written = true;
        let mut protected_pool = img(2, 500, 2);
        protected_pool.pool_referenced = true;

        let entries = [
            img(30, 200, 30),
            protected_gpu,
            img(10, 150, 10),
            protected_pool,
            img(20, 150, 20),
        ];

        assert_eq!(pick_evictions(&entries, 0), Vec::<u64>::new());
        assert_eq!(pick_evictions(&entries, 100), vec![10]);
        assert_eq!(pick_evictions(&entries, 250), vec![10, 20]);
        assert_eq!(pick_evictions(&entries, 1000), vec![10, 20, 30]);
    }

    #[test]
    fn eviction_pass_evicts_expired_aliases_and_reaches_low_watermark() {
        let mut old_alias = img(1, 100, 100);
        old_alias.aliased = true;
        let mut fresh_gpu = img(2, 400, 130);
        fresh_gpu.gpu_written = true;

        let entries = [old_alias, fresh_gpu, img(3, 300, 120), img(4, 300, 135)];
        // live = 1100, budget = 1000 -> target = 900.
        // old_alias (id=1) is idle for 40 >= EV_ALIAS_AGE (30) -> evicted first (projected=1000).
        // Still need 100 bytes -> LRU clean candidate id=3 (last_present=120) evicted (projected=700).
        let (evicted, projected) = plan_eviction_pass(&entries, 140, 1000);
        assert_eq!(evicted, vec![1, 3]);
        assert_eq!(projected, 700);
    }

    #[test]
    fn eviction_pass_under_budget_only_evicts_aged_entries() {
        let entries = [img(1, 100, 0), img(2, 100, 500)];
        let (evicted, projected) = plan_eviction_pass(&entries, 600, 1000);
        assert_eq!(evicted, vec![1]);
        assert_eq!(projected, 100);
    }
}
