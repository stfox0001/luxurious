//! Runs ordered world work (scheduled ticks, block entities) in parallel where it cannot interact.

use pumpkin_util::math::vector2::Vector2;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use super::tick_scope::TickScope;

/// Work in chunks at most this far apart runs one after the other. A redstone line, a piston
/// with its blocks and the updates around them stay within it.
const REGION_REACH: i32 = 3;

/// Less work than this is not worth splitting.
const MIN_SPLIT: usize = 64;

/// Runs `run` for every item, each as one element of `scope`. Items near each other run in
/// list order, as in vanilla, while groups of items far apart run in parallel.
pub fn run_in_regions<T: Sync>(
    scope: &TickScope<'_>,
    items: &[T],
    chunk_of: impl Fn(&T) -> Vector2<i32>,
    run: impl Fn(&T) + Sync,
) {
    let run = |item: &T| scope.element(|| run(item));
    if items.len() < MIN_SPLIT {
        items.iter().for_each(run);
        return;
    }
    pumpkin_inventory::packet_lock::debug_assert_no_leaf_locks();
    let chunks: Vec<_> = items.iter().map(chunk_of).collect();
    let regions = split_regions(&chunks);
    if regions.len() == 1 {
        items.iter().for_each(run);
        return;
    }
    scope.parallel(|| {
        regions.par_iter().with_max_len(1).for_each(|region| {
            for &index in region {
                run(&items[index]);
            }
        });
    });
}

/// Item indices per region, in list order.
fn split_regions(chunks: &[Vector2<i32>]) -> Vec<Vec<usize>> {
    let mut unassigned: FxHashSet<_> = chunks.iter().copied().collect();
    let mut region_of = FxHashMap::default();
    let mut regions = Vec::new();
    for (index, &chunk) in chunks.iter().enumerate() {
        if unassigned.remove(&chunk) {
            let region = regions.len();
            regions.push(Vec::new());
            let mut open = vec![chunk];
            while let Some(chunk) = open.pop() {
                region_of.insert(chunk, region);
                for x in -REGION_REACH..=REGION_REACH {
                    for z in -REGION_REACH..=REGION_REACH {
                        let neighbor = Vector2::new(chunk.x + x, chunk.y + z);
                        if unassigned.remove(&neighbor) {
                            open.push(neighbor);
                        }
                    }
                }
            }
        }
        regions[region_of[&chunk]].push(index);
    }
    regions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_chunks_share_a_region_in_list_order() {
        let at = |x| Vector2::new(x, 0);
        // 0 and 6 are connected through 3 only.
        let chunks = [at(6), at(20), at(0), at(3), at(20)];
        assert_eq!(split_regions(&chunks), vec![vec![0, 2, 3], vec![1, 4]]);
    }
}
