//! sandfix: portal copies (falling blocks through an end portal) between free region loops.
//!
//! Vanilla adds the copy to the destination level during the source level's tick, so every copy
//! of one source tick first ticks in the destination's tick of the same server tick, and the
//! copies keep the spacing (in ticks) the source sent them with. Free region loops have no common
//! tick, so the hand-off keeps that spacing by deadline instead:
//!
//! - a copy decided in a free region tick is **staged** under that region with
//!   `due = the region tick's deadline + one tick`;
//! - when the source region's tick ends, its staged copies are **published** at once, so the
//!   copies of one source tick are never split over two destination ticks;
//! - a destination region **lands** the published copies whose arrival chunk it owns at the
//!   start of its first tick whose deadline is at least `due` (the copy then ticks in that tick,
//!   before the region's entities, as vanilla's `addDuringTeleport` before the destination's
//!   entity tick). A destination that runs ahead lands them at its next tick start;
//! - each copy is taken exactly once: by its destination region, by the G phase's
//!   [`sweep`] (no region owns the arrival chunk, the world has no regions, or the copy waited
//!   longer than [`OVERDUE`]: it travels on a task that loads the chunk), by a world unload or by
//!   the shutdown ([`take_world`], [`take_all`]: the caller places it before the save).
//!
//! The queue logic is generic ([`Queue`]) so it is tested without worlds.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use pumpkin_util::math::position::BlockPos;
use rustc_hash::FxHashMap;

use crate::server::Server;
use crate::server::regions::region::{Region, WorldRegions};
use crate::server::regions::regionizer::{ChunkPos, RegionId};
use crate::world::portal::TeleportTransition;

use super::EntityBase;

/// A copy that waited this long (a destination that does not tick, a source tick that never
/// ended) travels on a task.
pub const OVERDUE: Duration = Duration::from_secs(1);

/// One queued copy: where it goes, when, and the payload.
pub struct Pending<T> {
    /// Earliest destination tick deadline (`i64::MIN`: the next tick).
    pub due: i64,
    /// [`crate::world::World::instance_id`] of the destination.
    pub world_instance: u64,
    /// The arrival chunk.
    pub chunk: ChunkPos,
    /// Queue order among equal `due`.
    seq: u64,
    queued: Instant,
    pub payload: T,
}

/// Staged (by source region, until its tick ends) and published copies.
pub struct Queue<T> {
    staged: FxHashMap<RegionId, Vec<Pending<T>>>,
    ready: Vec<Pending<T>>,
    next_seq: u64,
}

impl<T> Default for Queue<T> {
    fn default() -> Self {
        Self {
            staged: FxHashMap::default(),
            ready: Vec::new(),
            next_seq: 0,
        }
    }
}

impl<T> Queue<T> {
    /// Queues a copy: under `source` until [`Self::publish`], or at once without a source tick.
    pub fn stage(
        &mut self,
        source: Option<RegionId>,
        due: i64,
        world_instance: u64,
        chunk: ChunkPos,
        payload: T,
    ) {
        let pending = Pending {
            due,
            world_instance,
            chunk,
            seq: self.next_seq,
            queued: Instant::now(),
            payload,
        };
        self.next_seq += 1;
        match source {
            Some(region) => self.staged.entry(region).or_default().push(pending),
            None => self.ready.push(pending),
        }
    }

    /// The tick of `source` ended: its copies may land.
    pub fn publish(&mut self, source: RegionId) {
        if let Some(staged) = self.staged.remove(&source) {
            self.ready.extend(staged);
        }
    }

    /// Takes the published copies into `world_instance` that `owned` accepts and that are due
    /// by `deadline`, in `(due, queue)` order.
    pub fn take_due(
        &mut self,
        world_instance: u64,
        deadline: i64,
        owned: impl Fn(ChunkPos) -> bool,
    ) -> Vec<Pending<T>> {
        let (mut taken, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.ready)
            .into_iter()
            .partition(|pending| {
                pending.world_instance == world_instance
                    && pending.due <= deadline
                    && owned(pending.chunk)
            });
        self.ready = kept;
        taken.sort_by_key(|pending| (pending.due, pending.seq));
        taken
    }

    /// Takes every copy that `pick` selects (`true` second argument: still staged), in queue
    /// order.
    pub fn take_where(&mut self, pick: impl Fn(&Pending<T>, bool) -> bool) -> Vec<Pending<T>> {
        let mut taken = Vec::new();
        let ready = std::mem::take(&mut self.ready);
        for pending in ready {
            if pick(&pending, false) {
                taken.push(pending);
            } else {
                self.ready.push(pending);
            }
        }
        self.staged.retain(|_, staged| {
            let all = std::mem::take(staged);
            for pending in all {
                if pick(&pending, true) {
                    taken.push(pending);
                } else {
                    staged.push(pending);
                }
            }
            !staged.is_empty()
        });
        taken.sort_by_key(|pending| pending.seq);
        taken
    }

    /// Copies still queued (staged and published).
    #[must_use]
    pub fn len(&self) -> usize {
        self.ready.len() + self.staged.values().map(Vec::len).sum::<usize>()
    }

    /// Whether nothing is queued.
    #[cfg(test)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T> Pending<T> {
    /// How long the copy has waited.
    #[must_use]
    pub fn waited(&self) -> Duration {
        self.queued.elapsed()
    }
}

/// A portal copy with its destination.
pub struct PortalCopy {
    pub entity: Arc<dyn EntityBase>,
    pub transition: TeleportTransition,
}

static QUEUE: LazyLock<Mutex<Queue<PortalCopy>>> = LazyLock::new(|| Mutex::new(Queue::default()));
/// Copies queued (staged or published), read without the lock on every region tick start.
static QUEUED: AtomicUsize = AtomicUsize::new(0);

fn with_queue<R>(f: impl FnOnce(&mut Queue<PortalCopy>) -> R) -> R {
    let mut queue = QUEUE.lock().unwrap_or_else(PoisonError::into_inner);
    let out = f(&mut queue);
    QUEUED.store(queue.len(), Ordering::Release);
    out
}

/// Queues a free-loop copy whose destination is known (see the module docs). `source` is the
/// world the copy leaves (its current region tick gives the source deadline).
pub fn queue(
    server: &Server,
    source: &crate::world::World,
    entity: Arc<dyn EntityBase>,
    transition: TeleportTransition,
) {
    let region = crate::server::regions::region::current_in(source.instance_id);
    let deadline = region.as_ref().map_or(i64::MIN, |region| {
        region
            .tick_deadline_nanos
            .load(std::sync::atomic::Ordering::Acquire)
    });
    let due = if deadline == i64::MIN {
        i64::MIN
    } else {
        deadline.saturating_add(server.tick_rate_manager.nanoseconds_per_tick())
    };
    let world_instance = transition.new_world.instance_id;
    let chunk = BlockPos::floored_v(transition.position).chunk_position();
    with_queue(|queue| {
        queue.stage(
            region.map(|region| region.id),
            due,
            world_instance,
            chunk,
            PortalCopy { entity, transition },
        );
    });
}

/// The tick of region `source` ended (or unwound): its staged copies may land.
pub fn publish(source: RegionId) {
    if QUEUED.load(Ordering::Acquire) == 0 {
        return;
    }
    with_queue(|queue| queue.publish(source));
}

/// At the start of a tick of `region` (in its serial element): the copies due by its deadline
/// whose arrival chunk it owns enter their level. `deadline` `i64::MAX`: every one it owns.
pub fn land_owned(
    server: &Arc<Server>,
    world_instance: u64,
    regions: &WorldRegions,
    region: &Region,
    deadline: i64,
) {
    if QUEUED.load(Ordering::Acquire) == 0 {
        return;
    }
    let landing = with_queue(|queue| {
        queue.take_due(world_instance, deadline, |chunk| {
            regions.owner_id(chunk) == Some(region.id)
        })
    });
    for pending in landing {
        super::arrive_through_portal(server, pending.payload.entity, pending.payload.transition);
    }
}

/// The G phase: copies no region will land (the arrival chunk has no owner, the world has no
/// regions or is gone) and overdue ones travel on a task.
pub fn sweep(server: &Arc<Server>) {
    if QUEUED.load(Ordering::Acquire) == 0 {
        return;
    }
    let lost = with_queue(|queue| {
        queue.take_where(|pending, staged| {
            if pending.waited() >= OVERDUE {
                return true;
            }
            if staged {
                // It waits for its source tick's end.
                return false;
            }
            let world = &pending.payload.transition.new_world;
            world
                .regions()
                .is_none_or(|regions| regions.owner_id(pending.chunk).is_none())
        })
    });
    for pending in lost {
        let server_for_task = server.clone();
        let PortalCopy { entity, transition } = pending.payload;
        server.spawn_task(async move {
            super::arrive_through_portal_async_pub(&server_for_task, entity, transition).await;
        });
    }
}

/// Every queued copy into world `world_instance` (a world unload), exactly once.
pub fn take_world(world_instance: u64) -> Vec<PortalCopy> {
    if QUEUED.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    with_queue(|queue| queue.take_where(|pending, _| pending.world_instance == world_instance))
        .into_iter()
        .map(|pending| pending.payload)
        .collect()
}

/// Every queued copy (the shutdown), exactly once.
pub fn take_all() -> Vec<PortalCopy> {
    if QUEUED.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    with_queue(|queue| queue.take_where(|_, _| true))
        .into_iter()
        .map(|pending| pending.payload)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::Queue;
    use pumpkin_util::math::vector2::Vector2;

    const W: u64 = 7;
    const T: i64 = 50;

    fn names(taken: Vec<super::Pending<&'static str>>) -> Vec<&'static str> {
        taken.into_iter().map(|pending| pending.payload).collect()
    }

    /// A source tick's copies land together, only after the tick ended, at the first
    /// destination tick whose deadline reaches `due`; another world's and an unowned chunk's
    /// copies stay.
    #[test]
    fn copies_of_one_tick_land_together_when_due() {
        let mut queue = Queue::default();
        let here = Vector2::new(6, 0);
        let there = Vector2::new(-40, 0);
        queue.stage(Some(1), 100 + T, W, here, "a");
        queue.stage(Some(1), 100 + T, W, here, "b");
        queue.stage(Some(1), 100 + T, W + 1, here, "other world");
        queue.stage(Some(1), 100 + T, W, there, "unowned");
        let owned = |chunk: Vector2<i32>| chunk == Vector2::new(6, 0);
        assert!(
            queue.take_due(W, i64::MAX, owned).is_empty(),
            "staged until the source tick ends"
        );
        queue.publish(1);
        assert!(
            queue.take_due(W, 100 + T - 1, owned).is_empty(),
            "a destination tick before `due` lands nothing"
        );
        assert_eq!(names(queue.take_due(W, 100 + T + 20, owned)), ["a", "b"]);
        assert_eq!(queue.len(), 2);
        assert!(queue.take_due(W, i64::MAX, owned).is_empty(), "once");
    }

    /// The spacing of the source ticks is kept: copies of consecutive source ticks land in
    /// consecutive destination ticks, whatever the destination's phase.
    #[test]
    fn spacing_is_kept_by_deadline() {
        let mut queue = Queue::default();
        let chunk = Vector2::new(6, 0);
        for (tick, name) in [(0, "t0"), (1, "t1"), (3, "t3")] {
            queue.stage(Some(1), tick * T + T, W, chunk, name);
            queue.publish(1);
        }
        let phase = 17;
        let mut landed = Vec::new();
        for k in 0..6 {
            let deadline = k * T + phase;
            landed.push(names(queue.take_due(W, deadline, |_| true)));
        }
        assert_eq!(
            landed,
            [vec![], vec!["t0"], vec!["t1"], vec![], vec!["t3"], vec![]]
        );
    }

    /// The shutdown and the sweep take staged and published copies exactly once.
    #[test]
    fn take_where_takes_staged_and_published_once() {
        let mut queue = Queue::default();
        let chunk = Vector2::new(0, 0);
        queue.stage(Some(3), 0, W, chunk, "staged");
        queue.stage(None, i64::MIN, W, chunk, "ready");
        queue.stage(None, i64::MIN, W + 1, chunk, "elsewhere");
        assert_eq!(
            names(queue.take_where(|pending, _| pending.world_instance == W)),
            ["staged", "ready"]
        );
        assert_eq!(names(queue.take_where(|_, _| true)), ["elsewhere"]);
        assert!(queue.is_empty());
        queue.publish(3);
        assert!(queue.take_due(W, i64::MAX, |_| true).is_empty());
    }
}
