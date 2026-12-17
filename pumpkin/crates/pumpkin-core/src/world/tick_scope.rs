//! Which part of a world one tick covers.
//!
//! [`TickScope::World`] is the whole world, ticked as one unit. Every method returns exactly the
//! structure that the world tick reads without a scope, and every wrapper runs its closure
//! as is. So [`World::tick`] and `World::tick_in(server, &TickScope::World)` run the same code.
//!
//! [`TickScope::Region`] covers the chunks that one independent region owns (FINAL §3.6): the
//! region's players, its active chunks, its hot structures (block events, `tick_spawns`,
//! `handling_tick`), and every element runs inside the region's gate with the region as the
//! thread's region context.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use pumpkin_util::math::vector2::Vector2;
use rustc_hash::FxHashSet;

use super::World;
use crate::block::BlockEvent;
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::server::Server;
use crate::server::regions::gate;
use crate::server::regions::region::{self, Region, WorldRegions};

/// The part of a world that one tick covers.
pub enum TickScope<'a> {
    /// The whole world.
    World,
    /// The chunks that one region owns.
    Region(&'a RegionTick),
}

/// The kinds of region-scope turn that an entity or player gets at most once per lockstep pass.
///
/// A player or entity that moves into another region during its turn (an end gateway, chorus
/// fruit, a teleport in its packets) is found again by that region if it ticks later in the same
/// pass. Vanilla gives every entity each of these turns once per level tick, so the second
/// region skips the kinds the first already ran ([`TickScope::player_element`],
/// [`TickScope::entity_element`]). The kinds it has not run yet still run there, as they would
/// in a `global` tick after the move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnPhase {
    /// A player's inbound packets.
    Packets = 0,
    /// A player's tick.
    PlayerTick = 1,
    /// A player's `push_entities`.
    Push = 2,
    /// A player's touch of nearby entities.
    Touch = 3,
    /// An entity's turn in the entity list (with its passengers).
    Entity = 4,
}

/// Claims `phase` of the current pass for `base`: false when it already ran in this pass.
fn claim_turn(base: &crate::entity::Entity, phase: TurnPhase, pass: u64) -> bool {
    base.region_turns[phase as usize].swap(pass, Ordering::AcqRel) != pass
}

/// One region's view of a tick.
pub struct RegionTick {
    /// The region being ticked.
    pub region: Arc<Region>,
    /// Its world's region side (owner map, records).
    pub regions: Arc<WorldRegions>,
    /// Whether this region also runs the world's own step (day time, weather, sleep, autosave,
    /// world border, special spawners): true when it is the only region of its world.
    pub world_steps: bool,
    /// The pass id of this tick's turns ([`claim_turn`]): 0 for the world's lockstep pass
    /// ([`WorldRegions::pass`]), a fresh id for a tick on the region's own loop (S9).
    pub pass: u64,
}

impl RegionTick {
    /// The pass id of this tick's turns.
    #[inline]
    #[must_use]
    pub fn turn_pass(&self) -> u64 {
        if self.pass == 0 {
            self.regions.pass()
        } else {
            self.pass
        }
    }

    /// Whether this region owns `chunk` right now.
    #[must_use]
    pub fn owns(&self, chunk: Vector2<i32>) -> bool {
        self.regions.owner_id(chunk) == Some(self.region.id)
    }

    /// The world's players that stand in this region, in world list order.
    #[must_use]
    pub fn players(&self, world: &World) -> Vec<Arc<Player>> {
        world
            .players
            .load()
            .iter()
            .filter(|player| {
                !player.get_entity().is_removed() && self.owns(player.get_entity().chunk_pos.load())
            })
            .cloned()
            .collect()
    }
}

impl TickScope<'_> {
    /// The scope that covers the whole world.
    #[must_use]
    pub const fn is_world(&self) -> bool {
        matches!(self, Self::World)
    }

    /// The region this scope ticks.
    #[must_use]
    pub const fn region(&self) -> Option<&RegionTick> {
        match self {
            Self::World => None,
            Self::Region(region) => Some(region),
        }
    }

    /// The players this tick handles, in world list order.
    pub fn players(&self, world: &World) -> Arc<Vec<Arc<Player>>> {
        match self {
            Self::World => world.players.load_full(),
            Self::Region(region) => Arc::new(region.players(world)),
        }
    }

    /// The chunks this tick handles: chunks that are both active and in the scope.
    pub fn active_chunks(&self, world: &World) -> Arc<FxHashSet<Vector2<i32>>> {
        match self {
            Self::World => world
                .active_chunks
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            Self::Region(region) => region.region.chunk_set.load_full(),
        }
    }

    /// Whether the chunk ticks its blocks and is in the scope, read now rather than at tick
    /// start: active, or in a portal ticket's block-ticking ring.
    pub fn ticks_chunk(&self, world: &World, chunk: Vector2<i32>) -> bool {
        let active = world
            .active_chunks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&chunk)
            || world.portal_ticks_blocks_in(self, chunk);
        match self {
            Self::World => active,
            Self::Region(region) => active && region.owns(chunk),
        }
    }

    /// Whether the chunk belongs to this scope. Whether it is active is a separate question.
    #[must_use]
    pub fn owns_chunk(&self, chunk: Vector2<i32>) -> bool {
        match self {
            Self::World => true,
            Self::Region(region) => region.owns(chunk),
        }
    }

    /// Whether game elements run this tick (not frozen, or a `/tick step` is running).
    pub fn runs_normally(&self, server: &Server) -> bool {
        // Region passes follow the server's step state: freezing, stepping and sprinting run
        // every region inside the server tick (lockstep, S11), so each region runs exactly the
        // server's step ticks; free ticks never run while frozen.
        server.tick_rate_manager.runs_normally()
    }

    /// Whether this tick also advances the world's own clock and weather: world age, day time,
    /// weather, sleeping, autosave and memory cleaning, and the special spawners.
    #[must_use]
    pub const fn world_steps(&self) -> bool {
        match self {
            Self::World => true,
            Self::Region(region) => region.world_steps,
        }
    }

    /// Vanilla `ServerLevel.handlingTick` for this scope.
    pub fn handling_tick<'s>(&'s self, world: &'s World) -> &'s AtomicBool {
        match self {
            Self::World => &world.handling_tick,
            Self::Region(region) => &region.region.hot.handling_tick,
        }
    }

    /// The oldest block event queued for this scope (vanilla `blockEvents`) and its sequence
    /// number (0 for the whole world, which has none).
    pub(super) fn pop_block_event(&self, world: &World) -> Option<(u64, BlockEvent)> {
        match self {
            Self::World => world
                .synced_block_event_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pop()
                .map(|event| (0, event)),
            Self::Region(region) => region
                .region
                .hot
                .block_events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pop(),
        }
    }

    /// Puts block events back that waited for their chunk, in their order and with their
    /// sequence numbers.
    pub(super) fn requeue_block_events(&self, world: &World, events: Vec<(u64, BlockEvent)>) {
        match self {
            Self::World => {
                let mut queue = world
                    .synced_block_event_queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for (_, event) in events {
                    queue.push(event);
                }
            }
            Self::Region(region) => {
                let mut queue = region
                    .region
                    .hot
                    .block_events
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for (seq, event) in events {
                    queue.push(seq, event);
                }
            }
        }
    }

    /// Entities spawned during entity turns of this scope, with their turn order.
    pub(super) fn tick_spawns<'s>(
        &'s self,
        world: &'s World,
    ) -> &'s std::sync::Mutex<Vec<(u64, i32)>> {
        match self {
            Self::World => &world.tick_spawns,
            Self::Region(region) => &region.region.hot.tick_spawns,
        }
    }

    /// Runs one element of the tick: an entity turn, a block, fluid or block entity tick, a
    /// batch of random ticks, one block event, or one player's packets or tick.
    ///
    /// For the whole world this only runs `run`. Debug builds first check rule R3: an element
    /// never starts while the thread holds a leaf lock. For a region, `run` holds the region's
    /// gate (it waits while a chain borrowed the region) and runs as code of the region.
    #[inline]
    #[track_caller]
    pub fn element<R>(&self, run: impl FnOnce() -> R) -> R {
        match self {
            Self::World => {
                pumpkin_inventory::packet_lock::debug_assert_no_leaf_locks();
                run()
            }
            Self::Region(region) => gate::element(&region.region.gate, || {
                region::with_region(&region.region, run)
            }),
        }
    }

    /// [`Self::element`] for one player's packets, tick, push or touch. A region first checks
    /// again that the player still stands in it and was not removed (AR I5), and skips the
    /// player otherwise. It also skips a `phase` the player already had in this lockstep pass in
    /// another region ([`TurnPhase`]).
    #[inline]
    #[track_caller]
    pub fn player_element(&self, player: &Player, phase: TurnPhase, run: impl FnOnce()) {
        match self {
            Self::World => self.element(run),
            Self::Region(region) => {
                let base = player.get_entity();
                if base.is_removed() || !region.owns(base.chunk_pos.load()) {
                    return;
                }
                // The player's busy flag, as for an entity turn (S10 review fix): a player that
                // crossed into this region during another region's element is not run (nor
                // rebased) by two regions at once; this phase is skipped then.
                let me = region.region.id;
                if let Err(holder) =
                    base.region_busy
                        .compare_exchange(0, me, Ordering::AcqRel, Ordering::Acquire)
                {
                    if holder == me {
                        gate::protocol_violation(
                            "busy_exclusive",
                            format_args!(
                                "player {} started a second element in region {me}",
                                base.entity_id
                            ),
                        );
                    }
                    return;
                }
                let _release = BusyRelease(&base.region_busy, me, base.entity_id);
                if !claim_turn(base, phase, region.turn_pass()) {
                    return;
                }
                let clock = region.region.clock.load(Ordering::Relaxed);
                self.element(|| {
                    // S12 glue: a quit is a core root that borrowed this region; an element that
                    // waited for that borrow at its entry must not run the player it removed.
                    crate::server::regions::trace::note_id(i64::from(base.entity_id));
                    if base.is_removed() {
                        return;
                    }
                    // Lazy clock rebase (FINAL §3.8, S10), inside the region's element; the
                    // riders are walked even when the player is on the clock already.
                    crate::entity::stamps::adopt_clock(player, clock, me);
                    run();
                });
            }
        }
    }

    /// [`Self::element`] for one entity turn (with its passengers). A region checks again that
    /// the entity's chunk is its own, and takes the entity's busy flag for the turn, so two
    /// regions never run one entity at once: a turn whose flag is held is skipped. An entity
    /// that already had its turn in this lockstep pass (in a region it left during that turn) is
    /// skipped too ([`TurnPhase::Entity`]).
    #[inline]
    #[track_caller]
    pub fn entity_element(&self, entity: &dyn EntityBase, run: impl FnOnce()) {
        match self {
            Self::World => self.element(run),
            Self::Region(region) => {
                let base = entity.get_entity();
                if !region.owns(base.chunk_pos.load()) {
                    return;
                }
                let me = region.region.id;
                if let Err(holder) =
                    base.region_busy
                        .compare_exchange(0, me, Ordering::AcqRel, Ordering::Acquire)
                {
                    if holder == me {
                        gate::protocol_violation(
                            "busy_exclusive",
                            format_args!(
                                "entity {} started a second turn in region {me}",
                                base.entity_id
                            ),
                        );
                    }
                    return;
                }
                let _release = BusyRelease(&base.region_busy, me, base.entity_id);
                if !claim_turn(base, TurnPhase::Entity, region.turn_pass()) {
                    return;
                }
                // Lazy clock rebase (FINAL §3.8, S10): an entity whose stamps count on another
                // clock moves them onto the region's first, inside the region's element (its
                // passengers turn with it and move too).
                // The riders are walked even when the entity is on the clock already (a mob
                // that mounted it from another clock).
                let clock = region.region.clock.load(Ordering::Relaxed);
                self.element(|| {
                    // S12 glue: a chunk unload is a core root that borrowed this region; a turn
                    // that waited for that borrow at its entry must not run an unloaded entity.
                    // (Both entity loops already skip removed entities before the turn.)
                    crate::server::regions::trace::note_id(i64::from(base.entity_id));
                    if base.is_removed() {
                        return;
                    }
                    crate::entity::stamps::adopt_clock(entity, clock, me);
                    run();
                });
            }
        }
    }

    /// A point between elements where serial tick code may pause. For the whole world this
    /// does nothing; a region lends itself here if a chain is draining it.
    #[inline]
    pub fn checkpoint(&self) {
        match self {
            Self::World => {}
            Self::Region(_) => gate::safe_point(),
        }
    }

    /// How often this region was lent to a chain so far (0 for the whole world). A chain that
    /// borrowed the region between two elements may have changed its blocks and entities.
    #[must_use]
    pub fn lends(&self) -> u64 {
        match self {
            Self::World => 0,
            Self::Region(region) => region.region.gate.stats().lends.load(Ordering::Acquire),
        }
    }

    /// Runs a parallel phase. For the whole world this only runs `run`; a region's serial code
    /// leaves its element while it waits in the join (rule R2), and the pool workers run their
    /// own elements.
    #[inline]
    pub fn parallel<R>(&self, run: impl FnOnce() -> R) -> R {
        match self {
            Self::World => run(),
            Self::Region(_) => gate::parallel(run),
        }
    }
}

/// Clears an entity's busy flag when its region turn ends (or unwinds).
struct BusyRelease<'a>(&'a std::sync::atomic::AtomicU64, u64, i32);

impl Drop for BusyRelease<'_> {
    fn drop(&mut self) {
        if self.0.swap(0, Ordering::AcqRel) != self.1 {
            gate::protocol_violation(
                "busy_exclusive",
                format_args!(
                    "the busy flag of entity {} changed during a turn of region {}",
                    self.2, self.1
                ),
            );
        }
    }
}

/// The minimum split length for a parallel loop that code outside the tick can also reach
/// (FINAL rule R4).
///
/// Pass it to rayon's `with_min_len`. `1` is rayon's default, so the loop splits exactly as
/// it would without the call. A thread that must not wait for other threads' jobs will get
/// `usize::MAX`, so the loop runs on the calling thread and never joins.
///
/// The decision is the one R4 helper, [`crate::server::regions::access::par_min_len`], which
/// asks `parallel_allowed_here()`. In `global` mode it is always `1`.
#[inline]
#[must_use]
pub fn par_min_len() -> usize {
    crate::server::regions::access::par_min_len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_scope_runs_elements_as_is() {
        let scope = TickScope::World;
        assert!(scope.is_world());
        assert!(scope.world_steps());
        assert!(scope.region().is_none());
        assert!(scope.owns_chunk(Vector2::new(i32::MIN, i32::MAX)));
        assert_eq!(scope.element(|| 7), 7);
        assert_eq!(scope.parallel(|| 8), 8);
        scope.checkpoint();
        assert_eq!(par_min_len(), 1);
    }
}
