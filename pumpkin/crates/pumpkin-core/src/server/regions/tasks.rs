//! Region tasks (FINAL §3.9.3 step 4, §3.11 "structure / chunk-load entities").
//!
//! Work on a chunk
//! that a thread may not do itself (it has no chain and is not the owner's code), queued for the
//! region that owns the chunk. The owner runs it at the start of its next tick, inside its
//! serial element; the G phase runs the tasks whose chunk has no owner (any more).
//!
//! Tasks are kept per world and keyed by chunk, and the owner is looked up when they run, so a
//! merge or split between queueing and running needs no hand-over. Order: queue order among the
//! tasks one region (or G) runs.

use std::sync::{LazyLock, Mutex, PoisonError};

use dashmap::DashMap;

use super::region::{Region, WorldRegions};
use super::regionizer::ChunkPos;

/// Work for the owner of a chunk.
pub type RegionTask = Box<dyn FnOnce() + Send>;

type Queue = Mutex<Vec<(ChunkPos, RegionTask)>>;

/// Per world instance id.
static QUEUES: LazyLock<DashMap<u64, Queue>> = LazyLock::new(DashMap::new);

/// Queues `task` for the owner of `chunk` in world `world_instance`.
pub fn queue(world_instance: u64, chunk: ChunkPos, task: RegionTask) {
    QUEUES
        .entry(world_instance)
        .or_default()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((chunk, task));
}

/// Number of queued tasks of a world.
#[must_use]
pub fn queued(world_instance: u64) -> usize {
    QUEUES.get(&world_instance).map_or(0, |queue| {
        queue.lock().unwrap_or_else(PoisonError::into_inner).len()
    })
}

/// Takes the tasks of `world_instance` that `wanted` accepts (by the owner of their chunk now),
/// in queue order. No lock is held while the tasks run.
fn take(world_instance: u64, wanted: impl Fn(ChunkPos) -> bool) -> Vec<RegionTask> {
    let Some(queue) = QUEUES.get(&world_instance) else {
        return Vec::new();
    };
    let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
    if queue.is_empty() {
        return Vec::new();
    }
    let mut taken = Vec::new();
    let mut kept = Vec::with_capacity(queue.len());
    for (chunk, task) in queue.drain(..) {
        if wanted(chunk) {
            taken.push(task);
        } else {
            kept.push((chunk, task));
        }
    }
    *queue = kept;
    taken
}

/// Runs the queued tasks whose chunk `region` owns. Called by the region at its tick start, in
/// its serial element.
pub fn run_owned(regions: &WorldRegions, region: &Region) {
    for task in take(region.world_instance, |chunk| {
        regions.owner_id(chunk) == Some(region.id)
    }) {
        task();
    }
}

/// Runs the queued tasks of world `world_instance` whose chunk has no owner. Called by the G
/// phase while no region of the world ticks.
pub fn run_unowned(world_instance: u64, regions: &WorldRegions) {
    for task in take(world_instance, |chunk| regions.owner_id(chunk).is_none()) {
        task();
    }
}

/// Drops the queue of a world that is gone.
pub fn forget_world(world_instance: u64) {
    QUEUES.remove(&world_instance);
}
