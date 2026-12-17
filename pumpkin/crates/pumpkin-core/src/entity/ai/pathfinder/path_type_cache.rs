use pumpkin_util::math::vector3::Vector3;

use crate::entity::ai::pathfinder::node::PathType;
use rustc_hash::FxHashMap;

const CACHE_SIZE: usize = 4096;
const CACHE_MASK: usize = CACHE_SIZE - 1;

/// A slot holds an entry only while its stamp is the cache's: [`PathTypeCache::clear`] is one
/// increment instead of a 4096-slot fill, so a cleared cache can be reused (Lithium-style, see
/// [`take_pooled`]).
#[derive(Debug, Clone)]
pub struct PathTypeCache {
    positions: Vec<i64>,
    path_types: Vec<Option<PathType>>,
    stamps: Vec<u32>,
    stamp: u32,
    overflow_cache: FxHashMap<Vector3<i32>, PathType>,
}

/// Cleared caches kept for reuse on this thread.
const POOL_SIZE: usize = 4;

thread_local! {
    static POOL: std::cell::RefCell<Vec<PathTypeCache>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// An empty cache: a cleared one from this thread's pool, else a new one. A new cache allocates
/// and zeroes about 40 KiB, which a random-position search paid for each of its few lookups.
#[must_use]
pub fn take_pooled() -> PathTypeCache {
    if !pumpkin_util::lith::PATH_TYPE_CACHE_POOL.on() {
        return PathTypeCache::new();
    }
    // `try_with`: during thread teardown the pool may be gone; a new cache does the same job.
    POOL.try_with(|pool| pool.try_borrow_mut().ok().and_then(|mut pool| pool.pop()))
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Gives `cache` back to this thread's pool, cleared. Called from `PathfindingContext::drop`,
/// so it must never panic: while the thread's locals are being destroyed the cache is just
/// dropped.
pub fn give_back(mut cache: PathTypeCache) {
    if !pumpkin_util::lith::PATH_TYPE_CACHE_POOL.on() {
        return;
    }
    cache.clear();
    let _ = POOL.try_with(|pool| {
        if let Ok(mut pool) = pool.try_borrow_mut()
            && pool.len() < POOL_SIZE
        {
            pool.push(cache);
        }
    });
}

impl PathTypeCache {
    #[must_use]
    pub fn new() -> Self {
        Self {
            positions: vec![0; CACHE_SIZE],
            path_types: vec![None; CACHE_SIZE],
            stamps: vec![0; CACHE_SIZE],
            stamp: 1,
            overflow_cache: FxHashMap::default(),
        }
    }

    /// The slot's entry, `None` when it is empty or from before the last clear.
    fn slot(&self, index: usize) -> Option<PathType> {
        if self.stamps[index] == self.stamp {
            self.path_types[index]
        } else {
            None
        }
    }

    pub fn get_or_compute<F>(&mut self, pos: Vector3<i32>, compute_fn: F) -> PathType
    where
        F: FnOnce() -> PathType,
    {
        let key = Self::position_to_key(pos);
        let index = Self::key_to_index(key);

        if let Some(cached_type) = self.get_from_array(index, key) {
            return cached_type;
        }

        if let Some(&cached_type) = self.overflow_cache.get(&pos) {
            return cached_type;
        }

        let path_type = compute_fn();
        self.insert_internal(pos, key, index, path_type);
        path_type
    }

    #[must_use]
    pub fn get(&self, pos: Vector3<i32>) -> Option<PathType> {
        let key = Self::position_to_key(pos);
        let index = Self::key_to_index(key);

        if let Some(cached_type) = self.get_from_array(index, key) {
            return Some(cached_type);
        }

        self.overflow_cache.get(&pos).copied()
    }

    pub fn insert(&mut self, pos: Vector3<i32>, path_type: PathType) {
        let key = Self::position_to_key(pos);
        let index = Self::key_to_index(key);
        self.insert_internal(pos, key, index, path_type);
    }

    fn insert_internal(&mut self, pos: Vector3<i32>, key: i64, index: usize, path_type: PathType) {
        if self.slot(index).is_none() || self.positions[index] != key {
            self.positions[index] = key;
            self.path_types[index] = Some(path_type);
            self.stamps[index] = self.stamp;
        } else {
            self.overflow_cache.insert(pos, path_type);
        }
    }

    fn get_from_array(&self, index: usize, key: i64) -> Option<PathType> {
        if self.positions[index] == key {
            self.slot(index)
        } else {
            None
        }
    }

    pub fn invalidate(&mut self, pos: Vector3<i32>) {
        let key = Self::position_to_key(pos);
        let index = Self::key_to_index(key);

        if self.positions[index] == key && self.stamps[index] == self.stamp {
            self.path_types[index] = None;
        }

        self.overflow_cache.remove(&pos);
    }

    pub fn clear(&mut self) {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            // After 2^32 clears: start over with every slot empty.
            self.stamps.fill(0);
            self.path_types.fill(None);
            self.stamp = 1;
        }
        self.overflow_cache.clear();
    }

    fn position_to_key(pos: Vector3<i32>) -> i64 {
        ((i64::from(pos.x) & 0x03FF_FFFF) << 38)
            | ((i64::from(pos.z) & 0x03FF_FFFF) << 12)
            | (i64::from(pos.y) & 0xFFF)
    }

    const fn key_to_index(key: i64) -> usize {
        let hash = Self::hash_long(key);
        (hash as usize) & CACHE_MASK
    }

    const fn hash_long(mut x: i64) -> i64 {
        x ^= x >> 32;
        x = x.wrapping_mul(0xd6e8_feb8_6659_fd93u64 as i64);
        x ^= x >> 32;
        x = x.wrapping_mul(0xd6e8_feb8_6659_fd93u64 as i64);
        x ^= x >> 32;
        x
    }
}

impl Default for PathTypeCache {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cache cleared and reused answers every lookup like a new cache given the same calls.
    #[test]
    fn a_cleared_cache_behaves_like_a_new_one() {
        let types = [
            PathType::Open,
            PathType::Blocked,
            PathType::Water,
            PathType::Fence,
        ];
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        let mut reused = PathTypeCache::new();
        for context in 0..200 {
            let mut fresh = PathTypeCache::new();
            reused.clear();
            for _ in 0..(context % 7) * 300 + 20 {
                // A small box, so keys repeat and collide in the array and the overflow map.
                let pos = Vector3::new(
                    next(40) as i32 - 20,
                    next(12) as i32 + 60,
                    next(40) as i32 - 20,
                );
                match next(4) {
                    0 => {
                        let path_type = types[next(4) as usize];
                        fresh.insert(pos, path_type);
                        reused.insert(pos, path_type);
                    }
                    1 => {
                        fresh.invalidate(pos);
                        reused.invalidate(pos);
                    }
                    2 => {
                        let path_type = types[next(4) as usize];
                        assert_eq!(
                            fresh.get_or_compute(pos, || path_type),
                            reused.get_or_compute(pos, || path_type)
                        );
                    }
                    _ => assert_eq!(fresh.get(pos), reused.get(pos), "{pos:?}"),
                }
            }
        }
    }
}
