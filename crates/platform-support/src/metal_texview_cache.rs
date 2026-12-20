// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Secondary Apple Metal texture-view cache keyed by parent Metal texture identity (`U07`, `M16`,
//! `#425`).
//!
//! Adapted from `RedSolos/ocarina` `dm/gfx/nvn/nvn_mtl.m` (`vb_get`, `vb_put`, `vb_drop`) and
//! `dm/gfx/tests/t_view_cache.m` @ `bd3a19fdd8e214c75d4abe62822a2f0127d2f4df` (cherry-picked from
//! `seedds/nxnative` `ac55c6b430166aa701ce9506b37d6ef937617949`, `MIT`),
//! `Copyright (c) 2026 seedds` and `ocarina`/`nxnative` contributors. See
//! `crates/platform-support/licenses/nxnative-MIT.txt`.
//!
//! When a game recreates render-target texture objects every frame over persistent Metal storage
//! (or finalizes guest texture objects while reusing registered descriptor IDs), a primary cache
//! keyed by guest texture serial misses on every frame (~77 Metal views/frame across 39 persistent
//! textures). This secondary cache indexes views by `(base_texture_id, MetalViewKey)` while:
//! 1. Excluding guest-memory uploaded textures (`is_guest_upload == true`);
//! 2. Immediately dropping entries when the host retires the parent Metal texture
//!    (`on_parent_deferred_release(base_id, false)`);
//! 3. Evicting entries unused for **strictly more than** [`VB_AGE`] (`120`) frames on periodic
//!    sweeps; and
//! 4. Enforcing [`VB_MAX`] (`4096`) parent-texture sets via targeted oldest-entry eviction rather
//!    than full-table thrashing.

use std::collections::HashMap;

/// Number of associative view ways stored per parent Metal texture (`VC_WAYS = 4`).
pub const VC_WAYS: usize = 4;

/// Number of frames an unused parent-texture view set survives before ageing out (`VB_AGE = 120`).
pub const VB_AGE: u64 = 120;

/// Maximum number of parent Metal textures tracked concurrently (`VB_MAX = 4096`).
pub const VB_MAX: usize = 4096;

/// Descriptor parameters uniquely identifying a derived `MTLTexture` view on a given parent
/// Metal texture (`vc_key` in `nvn_mtl.m`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MetalViewKey {
    /// `MTLPixelFormat` raw identifier.
    pub pixel_format: u32,
    /// `MTLTextureType` raw identifier.
    pub texture_type: u8,
    /// Base mipmap level (`levels.location`).
    pub level_start: u32,
    /// Mipmap level count (`levels.length`).
    pub level_count: u32,
    /// Base array/cube slice (`slices.location`).
    pub slice_start: u32,
    /// Array/cube slice count (`slices.length`).
    pub slice_count: u32,
    /// Four-channel `MTLTextureSwizzleChannels` (`[r, g, b, a]`).
    pub swizzle: [u8; 4],
}

#[derive(Debug, Clone, Copy)]
struct WaySlot {
    key: MetalViewKey,
    view_id: u64,
}

#[derive(Debug, Clone)]
struct BaseViewSet {
    ways: [Option<WaySlot>; VC_WAYS],
    next_way: usize,
    last_used_frame: u64,
}

impl BaseViewSet {
    const fn new(frame: u64) -> Self {
        Self {
            ways: [None; VC_WAYS],
            next_way: 0,
            last_used_frame: frame,
        }
    }
}

/// Pure-Rust secondary Metal texture-view cache (`g_vb` in `nvn_mtl.m`).
#[derive(Debug, Clone, Default)]
pub struct MetalBaseViewCache {
    sets: HashMap<u64, BaseViewSet>,
    last_swept_frame: Option<u64>,
    hits: u64,
}

impl MetalBaseViewCache {
    /// Creates an empty secondary Metal texture-view cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of parent Metal textures currently tracked in the cache.
    #[must_use]
    pub fn tracked_textures(&self) -> usize {
        self.sets.len()
    }

    /// Total secondary-cache hits observed across all [`Self::lookup`] calls.
    #[must_use]
    pub const fn hits(&self) -> u64 {
        self.hits
    }

    /// Returns `true` when `base_texture_id` currently has an entry in the cache.
    #[must_use]
    pub fn contains_base(&self, base_texture_id: u64) -> bool {
        self.sets.contains_key(&base_texture_id)
    }

    /// Looks up a cached texture view `view_id` for `(base_texture_id, key)` at `current_frame`.
    ///
    /// Guest-memory uploaded textures (`is_guest_upload == true`) always bypass the cache and
    /// return `None`. On hit, updates the parent set's `last_used_frame` to `current_frame` and
    /// increments [`Self::hits`].
    pub fn lookup(
        &mut self,
        base_texture_id: u64,
        key: &MetalViewKey,
        current_frame: u64,
        is_guest_upload: bool,
    ) -> Option<u64> {
        if is_guest_upload {
            return None;
        }
        let set = self.sets.get_mut(&base_texture_id)?;
        for slot in set.ways.iter().flatten() {
            if &slot.key == key {
                set.last_used_frame = current_frame;
                self.hits = self.hits.saturating_add(1);
                return Some(slot.view_id);
            }
        }
        None
    }

    /// Inserts or updates `(key, view_id)` under `base_texture_id` at `current_frame`.
    ///
    /// Returns `false` without caching when `is_guest_upload == true`.
    pub fn insert(
        &mut self,
        base_texture_id: u64,
        key: MetalViewKey,
        view_id: u64,
        current_frame: u64,
        is_guest_upload: bool,
    ) -> bool {
        if is_guest_upload {
            return false;
        }

        if let Some(swept) = self.last_swept_frame {
            if current_frame < swept {
                self.last_swept_frame = Some(current_frame);
            }
        }

        let inserting_new = !self.sets.contains_key(&base_texture_id);
        let due_for_age_sweep = self
            .last_swept_frame
            .is_none_or(|swept| current_frame >= swept.saturating_add(VB_AGE));

        if due_for_age_sweep || (inserting_new && self.sets.len() >= VB_MAX) {
            self.last_swept_frame = Some(current_frame);
            self.sets
                .retain(|_, entry| entry.last_used_frame.saturating_add(VB_AGE) >= current_frame);
            while inserting_new && self.sets.len() >= VB_MAX {
                let oldest_id = self
                    .sets
                    .iter()
                    .min_by_key(|(&id, entry)| (entry.last_used_frame, id))
                    .map(|(&id, _)| id);
                if let Some(victim) = oldest_id {
                    self.sets.remove(&victim);
                } else {
                    break;
                }
            }
        }

        let set = self
            .sets
            .entry(base_texture_id)
            .or_insert_with(|| BaseViewSet::new(current_frame));
        set.last_used_frame = current_frame;

        for existing in set.ways.iter_mut().flatten() {
            if existing.key == key {
                existing.view_id = view_id;
                return true;
            }
        }

        let way = set.next_way % VC_WAYS;
        set.next_way = set.next_way.wrapping_add(1);
        set.ways[way] = Some(WaySlot { key, view_id });
        true
    }

    /// Notifies the cache of a deferred release on `base_texture_id` (`defer_obj_at` in `nvn_mtl.m`).
    ///
    /// When `keep_resident == false`, the host is retiring the underlying Metal texture and all
    /// cached views over it are dropped immediately (`returns true` if an entry was removed). When
    /// `keep_resident == true` (`defer_obj_unref`), cached views remain intact.
    pub fn on_parent_deferred_release(
        &mut self,
        base_texture_id: u64,
        keep_resident: bool,
    ) -> bool {
        if keep_resident {
            return false;
        }
        self.sets.remove(&base_texture_id).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn sample_key(swizzle_r: u8) -> MetalViewKey {
        MetalViewKey {
            pixel_format: 55,
            texture_type: 2,
            level_start: 0,
            level_count: 1,
            slice_start: 0,
            slice_count: 1,
            swizzle: [swizzle_r, swizzle_r, swizzle_r, 1],
        }
    }

    #[test]
    fn reuses_views_across_new_objects_and_distinguishes_swizzles() {
        let mut cache = MetalBaseViewCache::new();
        let rrr1 = sample_key(2);
        let r001 = MetalViewKey {
            swizzle: [2, 0, 0, 1],
            ..rrr1
        };
        assert!(cache.insert(100, rrr1, 5001, 1000, false));
        assert_eq!(cache.lookup(100, &rrr1, 1001, false), Some(5001));
        assert_eq!(cache.lookup(100, &r001, 1001, false), None);
        assert!(cache.insert(100, r001, 5002, 1001, false));
        assert_eq!(cache.lookup(100, &rrr1, 1002, false), Some(5001));
        assert_eq!(cache.lookup(100, &r001, 1002, false), Some(5002));
        assert_eq!(cache.hits(), 3);
    }

    #[test]
    fn parent_retirement_drops_only_when_not_kept_resident() {
        let mut cache = MetalBaseViewCache::new();
        let key = sample_key(2);
        cache.insert(200, key, 6001, 1000, false);
        assert!(!cache.on_parent_deferred_release(200, true));
        assert!(cache.contains_base(200));
        assert!(cache.on_parent_deferred_release(200, false));
        assert!(!cache.contains_base(200));
        assert_eq!(cache.lookup(200, &key, 1001, false), None);
    }

    #[test]
    fn entry_stays_at_exact_vb_age_and_evicts_past_vb_age() {
        let mut cache = MetalBaseViewCache::new();
        let key = sample_key(2);
        cache.insert(301, key, 7001, 2000, false);
        cache.insert(302, key, 7002, 2000, false);

        // Frame 2000 + VB_AGE: unused for exact VB_AGE (120) frames -> both stay.
        cache.insert(303, key, 7003, 2000 + VB_AGE, false);
        assert!(cache.contains_base(301));
        assert!(cache.contains_base(302));

        // Touch 301 at frame 2120; leave 302 untouched.
        assert_eq!(cache.lookup(301, &key, 2000 + VB_AGE, false), Some(7001));

        // Frame 2000 + 2 * VB_AGE (2240): 302 is 240 (> 120) frames old -> evicted; 301 is 120 -> stays!
        cache.insert(304, key, 7004, 2000 + 2 * VB_AGE, false);
        assert!(!cache.contains_base(302));
        assert!(cache.contains_base(301));
    }

    #[test]
    fn guest_uploaded_textures_never_enter_or_hit_cache() {
        let mut cache = MetalBaseViewCache::new();
        let key = sample_key(4);
        assert!(!cache.insert(400, key, 8001, 1000, true));
        assert_eq!(cache.tracked_textures(), 0);
        assert_eq!(cache.lookup(400, &key, 1000, true), None);
        assert_eq!(cache.hits(), 0);
    }

    #[test]
    fn hard_cap_vb_max_evicts_single_oldest_and_preserves_existing_updates() {
        let mut cache = MetalBaseViewCache::new();
        let key = sample_key(2);
        for i in 0..(VB_MAX as u64) {
            assert!(cache.insert(10_000 + i, key, 90_000 + i, 5000 + (i % 10), false));
        }
        assert_eq!(cache.tracked_textures(), VB_MAX);

        // Updating an already-cached base texture at capacity does not evict anything.
        let r001 = sample_key(3);
        assert!(cache.insert(10_000, r001, 99_999, 5015, false));
        assert_eq!(cache.tracked_textures(), VB_MAX);
        assert!(cache.contains_base(10_000));

        // Inserting one new base texture at capacity evicts ONLY the oldest entry (10_010 at frame 5000),
        // keeping the other 4,095 textures warm instead of wiping the table.
        assert!(cache.insert(99_000, key, 88_888, 5015, false));
        assert_eq!(cache.tracked_textures(), VB_MAX);
        assert!(!cache.contains_base(10_010));
        assert!(cache.contains_base(10_000));
        assert!(cache.contains_base(99_000));
    }

    #[test]
    fn backward_frame_reset_keeps_sweep_active() {
        let mut cache = MetalBaseViewCache::new();
        let key = sample_key(2);
        cache.insert(1, key, 101, 10_000, false);
        // Frame counter resets to 10: re-anchors last_swept_frame to 10.
        cache.insert(2, key, 102, 10, false);
        // Advance 121 frames past reset -> entry 2 at frame 10 is 121 frames old and sweeps cleanly!
        cache.insert(3, key, 103, 131, false);
        assert!(!cache.contains_base(2));
        assert!(cache.contains_base(3));
    }
}
