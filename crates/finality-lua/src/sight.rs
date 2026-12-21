//! Line-of-sight rays for one goal callback.
//!
//! The voxel walk itself is native (`finality_nav::raycast_voxels`); what costs
//! is the world read per voxel and the block-name lookup behind it. A goal that
//! asks about many neighbours in one callback would otherwise repeat both for
//! every ray, so one [`SightScan`] is shared by `mob:has_line_of_sight`,
//! `mob:raycast_blocks` and `mob:can_see` and:
//!
//! - caps the rays one callback may cast ([`MAX_RAYS_PER_CALLBACK`]);
//! - remembers which block keys are opaque, so each block type is resolved to a
//!   name once per callback instead of once per voxel;
//! - remembers cells already read as clear, so rays fanning out from the same
//!   eyes do not re-read the cells they share.
//!
//! A callback runs synchronously and the world cannot change under it, so the
//! caches live exactly as long as the scan and are never shared across
//! callbacks. Nothing here is saved or visible to a script except the error
//! raised when the budget is spent.

use crate::world_api::{RaycastHit, raycast_blocks};
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;

/// Rays one goal callback may cast across all sight queries. A herd of 100
/// animals at this cap is at most 3,200 rays a tick. Reuse results (a mob can
/// check each neighbour once, or only the few it is about to act on) instead of
/// asking every tick.
pub(crate) const MAX_RAYS_PER_CALLBACK: u32 = 32;

const CELL_SLOTS: usize = 128;

type Cell = [i32; 3];

/// Raised as a Luau error when a callback casts more rays than allowed.
pub(crate) const BUDGET_MESSAGE: &str = "line-of-sight budget spent: at most 32 rays per goal \
     callback across has_line_of_sight, raycast_blocks and can_see; reuse earlier results";

struct State<K> {
    rays: u32,
    reads: u64,
    resolves: u64,
    cells: [Option<Cell>; CELL_SLOTS],
    opaque: HashMap<K, bool>,
}

/// Shared ray state for one goal callback, generic over the block key so tests
/// can drive it without a game.
pub(crate) struct SightScan<K> {
    state: Mutex<State<K>>,
}

/// Why a ray was not cast.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BudgetSpent;

impl<K: Copy + Eq + Hash> SightScan<K> {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                rays: 0,
                reads: 0,
                resolves: 0,
                cells: [None; CELL_SLOTS],
                opaque: HashMap::new(),
            }),
        }
    }

    /// Cast one ray. `read` returns the block key at a cell (`None` when it is
    /// not loaded, which blocks sight). `is_opaque` resolves a key, and is
    /// called at most once per distinct key per scan.
    pub fn cast(
        &self,
        from: [f64; 3],
        to: [f64; 3],
        mut read: impl FnMut(Cell) -> Option<K>,
        mut is_opaque: impl FnMut(K) -> bool,
    ) -> Result<Option<RaycastHit>, BudgetSpent> {
        let mut state = self.state.lock().unwrap();
        if state.rays >= MAX_RAYS_PER_CALLBACK {
            return Err(BudgetSpent);
        }
        state.rays += 1;
        let State {
            reads,
            resolves,
            cells,
            opaque,
            ..
        } = &mut *state;
        Ok(raycast_blocks(from, to, |x, y, z| {
            let pos = [x, y, z];
            let slot = (x as usize ^ (y as usize).wrapping_mul(37) ^ (z as usize).wrapping_mul(17))
                % CELL_SLOTS;
            if cells[slot] == Some(pos) {
                return false;
            }
            *reads += 1;
            let blocked = match read(pos) {
                None => true,
                Some(key) => *opaque.entry(key).or_insert_with(|| {
                    *resolves += 1;
                    is_opaque(key)
                }),
            };
            // Only clear cells are remembered; a collision just re-reads.
            if !blocked {
                cells[slot] = Some(pos);
            }
            blocked
        }))
    }

    /// Rays cast so far.
    #[cfg(test)]
    pub fn rays(&self) -> u32 {
        self.state.lock().unwrap().rays
    }

    /// World reads and name resolutions so far.
    #[cfg(test)]
    pub fn cost(&self) -> (u64, u64) {
        let s = self.state.lock().unwrap();
        (s.reads, s.resolves)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    // Key 0 is air; key 1 is stone. A wall of stone at x == 10.
    fn world(c: Cell) -> Option<u32> {
        Some(u32::from(c[0] == 10))
    }

    #[test]
    fn clear_and_blocked_rays_match_the_uncached_result() {
        let scan = SightScan::new();
        let eye = [0.5, 1.5, 0.5];
        let clear = scan.cast(eye, [8.5, 1.5, 0.5], world, |k| k == 1);
        let blocked = scan.cast(eye, [12.5, 1.5, 0.5], world, |k| k == 1);
        assert_eq!(clear.unwrap().map(|h| h.block), None);
        assert_eq!(blocked.unwrap().map(|h| h.block), Some([10, 1, 0]));
        // An unloaded cell blocks sight. Fresh scan: cells the first one saw
        // clear stay clear for the rest of that callback.
        let unloaded = SightScan::new().cast(eye, [4.5, 1.5, 0.5], |_| None::<u32>, |_| false);
        assert_eq!(unloaded.unwrap().map(|h| h.block), Some([0, 1, 0]));
    }

    #[test]
    fn each_block_key_resolves_once_and_shared_cells_read_once() {
        let scan = SightScan::new();
        let eye = [0.5, 1.5, 0.5];
        for z in 0..8 {
            let hit = scan
                .cast(eye, [8.5, 1.5, f64::from(z) + 0.5], world, |k| k == 1)
                .unwrap();
            assert!(hit.is_none());
        }
        let (reads, resolves) = scan.cost();
        assert_eq!(resolves, 1, "air resolved once, not once per voxel");
        // Eight 8-block rays walk ~64 cells; the ones near the eye are shared.
        assert!(reads < 8 * 9, "reads {reads}");
    }

    #[test]
    fn budget_is_shared_and_errors_instead_of_reporting_blocked() {
        let scan = SightScan::new();
        let eye = [0.5, 1.5, 0.5];
        for _ in 0..MAX_RAYS_PER_CALLBACK {
            scan.cast(eye, [3.5, 1.5, 0.5], world, |k| k == 1).unwrap();
        }
        assert_eq!(scan.rays(), MAX_RAYS_PER_CALLBACK);
        assert_eq!(
            scan.cast(eye, [3.5, 1.5, 0.5], world, |k| k == 1),
            Err(BudgetSpent)
        );
        // A fresh callback gets a fresh budget and fresh caches.
        let next = SightScan::new();
        assert!(next.cast(eye, [3.5, 1.5, 0.5], world, |k| k == 1).is_ok());
    }

    /// `cargo test -p finality-lua --release -- --ignored --nocapture sight_probe`
    ///
    /// Synthetic world, so this prices the ray walk and the caches, not the
    /// game's block lookup. The live number needs the populated-herd fixture in
    /// `horizon-client` (`finality_los_populated_goals`).
    #[test]
    #[ignore = "timing probe"]
    fn sight_probe() {
        let eye = [0.5, 1.5, 0.5];
        let mut worst = std::time::Duration::ZERO;
        let (mut reads, mut resolves) = (0u64, 0u64);
        for _ in 0..100 {
            let start = Instant::now();
            let scan = SightScan::new();
            for i in 0..MAX_RAYS_PER_CALLBACK {
                let a = f64::from(i) * 0.2;
                let _ = scan.cast(
                    eye,
                    [9.5, 1.5 + a.sin() * 4.0, 0.5 + a.cos() * 20.0],
                    world,
                    |k| k == 1,
                );
            }
            worst = worst.max(start.elapsed());
            let (r, s) = scan.cost();
            reads += r;
            resolves += s;
        }
        println!(
            "100 callbacks x {MAX_RAYS_PER_CALLBACK} rays: worst callback {worst:?}, {} reads and {} name lookups per callback",
            reads / 100,
            resolves / 100
        );
    }
}
