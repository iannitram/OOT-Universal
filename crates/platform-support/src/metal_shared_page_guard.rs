// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Two-phase shared-page dirty-pool tracker preventing missed guest writes on 16 KiB host pages.
//!
//! Adapted from `RedSolos/ocarina` (`dm/gfx/nvn/nvn_dirty.c` and
//! `dm/gfx/tests/t_dirty_race.c` @ `453d67571750567fd87feebe4c1692af5f756bfb`,
//! cherry-picked from `1e69c180cea86e9498f36e40eec7232e412aacbd`, PR `#2136`).
//!
//! Copyright (c) 2026 Eliran Zach (thehobbit85)
//! Copyright (c) 2026 seedds and ocarina/nxnative contributors

use std::collections::{BTreeMap, BTreeSet};

/// Alignment of guest NVN memory pools (4 KiB).
pub const GUEST_POOL_ALIGN: u64 = 4096;

/// Size of an Apple Silicon / arm64 host page (16 KiB).
pub const HOST_PAGE_BYTES: u64 = 16_384;

/// Protection state of one 16 KiB host page in the dirty tracker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostPageState {
    /// Page is read-only; writes fault and mark overlapping pools dirty.
    Protected,
    /// Page has been hashed while read-only and claimed for opening (Phase 1).
    Busy,
    /// Page has been made writable for zero-copy pool buffer access (Phase 2).
    OpenWritable,
}

/// Byte range occupied by one guest NVN memory pool inside the tracked backing store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolRange {
    /// Unique identifier for the guest pool.
    pub pool_id: u64,
    /// Starting byte offset relative to the backing store base (4 KiB-aligned).
    pub base: u64,
    /// Length in bytes (non-zero).
    pub len: u64,
}

impl PoolRange {
    /// Exclusive end byte offset (`base + len`), saturating on overflow.
    #[must_use]
    pub const fn end(self) -> u64 {
        self.base.saturating_add(self.len)
    }

    /// Returns `true` when `base` is aligned to [`GUEST_POOL_ALIGN`], `len > 0`,
    /// and `base + len` does not overflow `u64`.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.len > 0
            && self.base.is_multiple_of(GUEST_POOL_ALIGN)
            && self.base.checked_add(self.len).is_some()
    }
}

/// Contiguous run of host pages transitioned from [`HostPageState::Busy`] to
/// [`HostPageState::OpenWritable`] in a single batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenedRun {
    /// First host page index in the run.
    pub page_index: u64,
    /// Number of consecutive host pages in the run.
    pub page_count: u64,
}

#[derive(Debug, Clone)]
struct TrackedPool {
    range: PoolRange,
    first_page: u64,
    /// Baseline read-only hashes indexed by `page_index - first_page` while opened.
    baseline_hashes: Vec<Option<u64>>,
    /// Generation counter incremented whenever a write is detected on a page overlapping this pool.
    dirty_gen: u64,
}

/// Pure-Rust model of the two-phase shared-page dirty-pool open/close protocol.
///
/// Adjacent 4 KiB-aligned guest pools can share a 16 KiB host page. Opening each pool
/// individually (hash then make writable) lets a concurrent guest store land in the second
/// pool's slice before its baseline hash is captured, so the close check sees matching hashes
/// and misses the write. [`Self::open_two_phase`] fixes this by hashing and claiming every
/// overlapping `Protected` host page as [`HostPageState::Busy`] in Phase 1 before making any
/// page [`HostPageState::OpenWritable`] in Phase 2.
#[derive(Debug, Clone)]
pub struct SharedPageDirtyTracker {
    memory: Vec<u8>,
    page_states: Vec<HostPageState>,
    pools: Vec<TrackedPool>,
    generation: u64,
}

impl SharedPageDirtyTracker {
    /// Creates a new tracker managing `page_count` host pages of [`HOST_PAGE_BYTES`] bytes each.
    #[must_use]
    pub fn new(page_count: usize) -> Self {
        Self {
            memory: vec![0u8; page_count.saturating_mul(HOST_PAGE_BYTES as usize)],
            page_states: vec![HostPageState::OpenWritable; page_count],
            pools: Vec::new(),
            generation: 0,
        }
    }

    /// Returns a slice of the backing memory store.
    #[must_use]
    pub fn memory(&self) -> &[u8] {
        &self.memory
    }

    /// Returns a mutable slice of the backing memory store (simulating guest stores).
    pub fn memory_mut(&mut self) -> &mut [u8] {
        &mut self.memory
    }

    /// Returns the current [`HostPageState`] for `page_index`, if in bounds.
    #[must_use]
    pub fn page_state(&self, page_index: usize) -> Option<HostPageState> {
        self.page_states.get(page_index).copied()
    }

    /// Returns the current global dirty generation counter.
    #[must_use]
    pub const fn now(&self) -> u64 {
        self.generation
    }

    /// Registers a guest pool range. Returns `false` if invalid or out of backing-store bounds.
    pub fn add_pool(&mut self, range: PoolRange) -> bool {
        if !range.is_valid() || range.end() > self.memory.len() as u64 {
            return false;
        }
        let first_page = range.base / HOST_PAGE_BYTES;
        let last_page = (range.end() - 1) / HOST_PAGE_BYTES;
        let page_span = (last_page - first_page + 1) as usize;
        self.pools.push(TrackedPool {
            range,
            first_page,
            baseline_hashes: vec![None; page_span],
            dirty_gen: 0,
        });
        true
    }

    /// Removes a previously registered pool by `pool_id`.
    pub fn remove_pool(&mut self, pool_id: u64) -> bool {
        let before = self.pools.len();
        self.pools.retain(|p| p.range.pool_id != pool_id);
        self.pools.len() != before
    }

    /// Marks all host pages overlapping `pool_id` as [`HostPageState::Protected`].
    pub fn protect_pool(&mut self, pool_id: u64) -> bool {
        let Some(pool) = self.pools.iter().find(|p| p.range.pool_id == pool_id) else {
            return false;
        };
        let start = pool.first_page as usize;
        let end = start + pool.baseline_hashes.len();
        for st in &mut self.page_states[start..end] {
            *st = HostPageState::Protected;
        }
        true
    }

    /// Returns `true` when `pool_id` has been marked dirty strictly after `stamp`.
    #[must_use]
    pub fn is_dirty_since(&self, pool_id: u64, stamp: u64) -> bool {
        self.pools
            .iter()
            .find(|p| p.range.pool_id == pool_id)
            .is_some_and(|p| p.dirty_gen > stamp)
    }

    /// Opens all host pages overlapping `[addr, addr + len)` using the fixed **two-phase**
    /// protocol from `RedSolos/ocarina` PR `#2136`.
    ///
    /// - Phase 1: hash every overlapping [`HostPageState::Protected`] host page once while still
    ///   read-only and mark it [`HostPageState::Busy`], recording that baseline hash for every
    ///   overlapping pool.
    /// - Phase 2: coalesce consecutive `Busy` pages into [`OpenedRun`] batches, transition them
    ///   to [`HostPageState::OpenWritable`], and invoke `on_run_opened(run, &mut memory)`.
    pub fn open_two_phase<F>(&mut self, addr: u64, len: u64, mut on_run_opened: F) -> Vec<OpenedRun>
    where
        F: FnMut(OpenedRun, &mut [u8]),
    {
        if len == 0 {
            return Vec::new();
        }
        let open_end = addr
            .checked_add(len)
            .unwrap_or(self.memory.len() as u64)
            .min(self.memory.len() as u64);
        if open_end <= addr {
            return Vec::new();
        }
        let mut claimed_pages: Vec<u64> = Vec::new();
        let mut page_hashes: BTreeMap<usize, u64> = BTreeMap::new();

        // Phase 1: hash each protected page once while read-only and claim as Busy.
        for pool in &mut self.pools {
            if open_end <= pool.range.base || addr >= pool.range.end() {
                continue;
            }
            let lo = addr.max(pool.range.base);
            let hi = open_end.min(pool.range.end());
            let first = lo / HOST_PAGE_BYTES;
            let last = (hi - 1) / HOST_PAGE_BYTES;
            for p in first..=last {
                let idx = p as usize;
                let rel = (p - pool.first_page) as usize;
                match self.page_states[idx] {
                    HostPageState::Protected => {
                        let hash = *page_hashes
                            .entry(idx)
                            .or_insert_with(|| hash_host_page(&self.memory, idx));
                        pool.baseline_hashes[rel] = Some(hash);
                        self.page_states[idx] = HostPageState::Busy;
                        claimed_pages.push(p);
                    }
                    HostPageState::Busy => {
                        let hash = *page_hashes
                            .entry(idx)
                            .or_insert_with(|| hash_host_page(&self.memory, idx));
                        pool.baseline_hashes[rel] = Some(hash);
                    }
                    HostPageState::OpenWritable => {}
                }
            }
        }

        // Phase 2: coalesce consecutive Busy pages into runs and open them writable.
        claimed_pages.sort_unstable();
        claimed_pages.dedup();
        let mut runs = Vec::new();
        let mut i = 0;
        while i < claimed_pages.len() {
            let start = claimed_pages[i];
            let mut count = 1u64;
            while i + (count as usize) < claimed_pages.len()
                && claimed_pages[i + (count as usize)] == start + count
            {
                count += 1;
            }
            for offset in 0..count {
                self.page_states[(start + offset) as usize] = HostPageState::OpenWritable;
            }
            let run = OpenedRun {
                page_index: start,
                page_count: count,
            };
            on_run_opened(run, &mut self.memory);
            runs.push(run);
            i += count as usize;
        }
        runs
    }

    /// Re-hashes all opened pages against each pool's Phase-1 baseline hash, marks changed
    /// pools dirty with a new generation stamp, re-protects those pages, and returns the
    /// sorted list of dirty `pool_id` values.
    pub fn close_and_detect_dirty(&mut self) -> Vec<u64> {
        let mut dirty_pools = BTreeSet::new();
        let mut to_protect = BTreeSet::new();
        let mut next_gen = self.generation;

        for pool in &mut self.pools {
            let mut pool_changed = false;
            for (rel, slot) in pool.baseline_hashes.iter_mut().enumerate() {
                let Some(baseline) = slot.take() else {
                    continue;
                };
                let page_idx = (pool.first_page as usize) + rel;
                to_protect.insert(page_idx);
                let current = hash_host_page(&self.memory, page_idx);
                if current != baseline {
                    pool_changed = true;
                }
            }
            if pool_changed {
                if next_gen == self.generation {
                    next_gen = self.generation.saturating_add(1);
                }
                pool.dirty_gen = next_gen;
                dirty_pools.insert(pool.range.pool_id);
            }
        }

        self.generation = next_gen;
        for page_idx in to_protect {
            self.page_states[page_idx] = HostPageState::Protected;
        }

        dirty_pools.into_iter().collect()
    }
}

/// Deterministic FNV-1a 64-bit hash over one 16 KiB host page.
#[must_use]
pub fn hash_host_page(memory: &[u8], page_index: usize) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let start = page_index.saturating_mul(HOST_PAGE_BYTES as usize);
    let end = start
        .saturating_add(HOST_PAGE_BYTES as usize)
        .min(memory.len());
    let mut hash = FNV_OFFSET;
    for &byte in &memory[start..end] {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reproduces `t_dirty_race::open_shared_page`:
    /// - Pool A occupies `[0, 12 KiB)` (ends inside host page 0).
    /// - Pool B occupies `[12 KiB, 32 KiB)` (starts inside host page 0).
    ///
    /// Both share 16 KiB host page 0.
    #[test]
    fn shared_page_no_writes_keeps_both_pools_clean() {
        let mut tracker = SharedPageDirtyTracker::new(3);
        let na = HOST_PAGE_BYTES - GUEST_POOL_ALIGN; // 12 KiB
        let nb = HOST_PAGE_BYTES + GUEST_POOL_ALIGN; // 20 KiB
        assert!(tracker.add_pool(PoolRange {
            pool_id: 1,
            base: 0,
            len: na
        }));
        assert!(tracker.add_pool(PoolRange {
            pool_id: 2,
            base: na,
            len: nb
        }));
        let stamp = tracker.now();
        assert!(tracker.protect_pool(1));
        assert!(tracker.protect_pool(2));

        let runs = tracker.open_two_phase(0, 2 * HOST_PAGE_BYTES, |_run, _mem| {});
        assert_eq!(
            runs,
            vec![OpenedRun {
                page_index: 0,
                page_count: 2
            }]
        );
        let dirty = tracker.close_and_detect_dirty();
        assert!(dirty.is_empty());
        assert!(!tracker.is_dirty_since(1, stamp));
        assert!(!tracker.is_dirty_since(2, stamp));
        assert_eq!(tracker.page_state(0), Some(HostPageState::Protected));
    }

    #[test]
    fn two_phase_open_catches_write_to_pool_b_in_shared_page() {
        let mut tracker = SharedPageDirtyTracker::new(3);
        let na = HOST_PAGE_BYTES - GUEST_POOL_ALIGN;
        let nb = HOST_PAGE_BYTES + GUEST_POOL_ALIGN;
        assert!(tracker.add_pool(PoolRange {
            pool_id: 1,
            base: 0,
            len: na
        }));
        assert!(tracker.add_pool(PoolRange {
            pool_id: 2,
            base: na,
            len: nb
        }));
        let stamp = tracker.now();
        assert!(tracker.protect_pool(1));
        assert!(tracker.protect_pool(2));

        // Simulate guest store to Pool B's slice of shared host page 0 immediately after opening.
        tracker.open_two_phase(0, 2 * HOST_PAGE_BYTES, |run, mem| {
            if run.page_index == 0 {
                mem[(na + 16) as usize] = 9;
            }
        });
        assert_eq!(tracker.memory()[(na + 16) as usize], 9);

        let dirty = tracker.close_and_detect_dirty();
        assert_eq!(dirty, vec![1, 2]);
        assert!(tracker.is_dirty_since(2, stamp));
    }

    /// Demonstrates why the old single-pass order missed Pool B's write.
    #[test]
    fn single_pass_buggy_order_demonstrates_missed_write() {
        let na = HOST_PAGE_BYTES - GUEST_POOL_ALIGN;
        let mut mem = vec![0u8; 2 * HOST_PAGE_BYTES as usize];

        // Pool A hashes page 0 while read-only, opens page 0 writable.
        let hash_a_before = hash_host_page(&mem, 0);
        // Guest writes into Pool B's slice of shared page 0 right after Pool A opens it.
        mem[(na + 16) as usize] = 9;
        // Pool B hashes page 0 AFTER the write already landed!
        let hash_b_before = hash_host_page(&mem, 0);

        let hash_after = hash_host_page(&mem, 0);
        assert_ne!(hash_a_before, hash_after); // Pool A sees the write
        assert_eq!(hash_b_before, hash_after); // Pool B misses the write!
    }

    #[test]
    fn rejects_unaligned_and_out_of_bounds_pools() {
        let mut tracker = SharedPageDirtyTracker::new(2);
        assert!(!tracker.add_pool(PoolRange {
            pool_id: 1,
            base: 128,
            len: 4096
        }));
        assert!(!tracker.add_pool(PoolRange {
            pool_id: 2,
            base: 0,
            len: 0
        }));
        assert!(!tracker.add_pool(PoolRange {
            pool_id: 3,
            base: 0,
            len: 3 * HOST_PAGE_BYTES
        }));
        assert!(!tracker.add_pool(PoolRange {
            pool_id: 4,
            base: u64::MAX - GUEST_POOL_ALIGN + 1,
            len: 2 * GUEST_POOL_ALIGN,
        }));
    }

    #[test]
    fn duplicate_and_overlapping_pools_share_single_phase1_baseline() {
        let mut tracker = SharedPageDirtyTracker::new(2);
        assert!(tracker.add_pool(PoolRange {
            pool_id: 1,
            base: 0,
            len: 8192
        }));
        assert!(tracker.add_pool(PoolRange {
            pool_id: 2,
            base: 4096,
            len: 8192
        }));
        assert!(tracker.add_pool(PoolRange {
            pool_id: 3,
            base: 0,
            len: 8192
        }));
        assert!(tracker.protect_pool(1));
        assert!(tracker.protect_pool(2));
        assert!(tracker.protect_pool(3));

        tracker.open_two_phase(0, HOST_PAGE_BYTES, |_run, mem| {
            mem[6000] = 0x5A;
        });
        assert_eq!(tracker.close_and_detect_dirty(), vec![1, 2, 3]);
    }
}
