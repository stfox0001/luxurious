//! Vanilla `CollectingNeighborUpdater`: neighbour and shape updates run as one chain per world,
//! depth first, and a chain stops taking entries at `max-chained-neighbor-updates`.
//!
//! Vanilla semantics kept here:
//! - Every submission is one entry and counts once: a six-neighbour update
//!   (`updateNeighborsAt`, vanilla `MultiNeighborUpdate`) as much as a single neighbour or shape
//!   update. Skipped entries count too.
//! - The entry submitted when the count has reached the limit and every later one are skipped,
//!   whole. The first skipped one is logged once, with the position it was submitted for (the
//!   source block of a six-neighbour update).
//! - Updates submitted while one runs go before everything queued earlier, first submitted
//!   first, also between two neighbours of a six-neighbour update.
//! - The count goes back to 0 only when the chain has run out (or unwound).
//! - A negative limit means no limit.
//! - Each world has its own chain: an update a chain causes in another world starts that
//!   world's chain at once and runs it to the end before returning (vanilla has one updater per
//!   level).
//!
//! The running chains are per thread. A chain runs to its end on the thread that started it,
//! and vanilla re-enters a level's updater only from inside that updater's own updates, which
//! here run on the same thread; so the count of a chain is vanilla's count of that level. Two
//! chains that run at the same time on two threads (parallel entity or region ticks) are two
//! chains vanilla would run one after the other, each from 0. Only a write from another
//! thread while a chain runs (a plugin handler on its own thread) starts its own chain instead
//! of joining.
//!
//! In region scope a chain stays one chain with one counter wherever it reaches: the chain is
//! this thread's, and an update for a chunk another region owns runs with that region borrowed.
//!
//! Shape updates carry vanilla's `updateLimit` (512 at a plain `setBlock`): a block written by a
//! shape update (`Block.updateOrDestroy`) passes its own limit on, one less for the shape updates
//! it submits, and a write at limit 0 submits none (`Level.setBlock`: `updateLimit > 0`). So a
//! cascade of shape updates (a column of carpets losing its support) stops after 512 levels.
//!
//! A panic in an update ends the chain like vanilla's `finally` in `runUpdates`: everything
//! queued and staged is dropped and the count is 0 again, what already ran stays. Where the
//! panic is caught is `update_suppression`.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::thread::LocalKey;

use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_world::world::BlockFlags;
use tracing::error;

use super::World;

/// Vanilla `server.properties` `max-chained-neighbor-updates` default.
pub const DEFAULT_MAX_CHAINED_NEIGHBOR_UPDATES: i32 = 1_000_000;

/// Vanilla's default `updateLimit` of `setBlock`, `updateOrDestroy` and `updateNeighbourShapes`.
pub const DEFAULT_UPDATE_LIMIT: i32 = 512;

#[derive(Clone, Copy)]
enum UpdateKind {
    Neighbor {
        position: BlockPos,
        source_position: BlockPos,
        source_block: BlockId,
        include_fluid: bool,
    },
    /// Vanilla `FullNeighborUpdate` (`Level.neighborChanged(state, ...)`, the comparator
    /// updates of `updateNeighbourForOutputSignal`): the block is told with the state it had
    /// when the update was submitted, not the one it has when the update runs.
    Full {
        position: BlockPos,
        state_id: BlockStateId,
        source_block: BlockId,
    },
    Shape {
        position: BlockPos,
        direction: BlockDirection,
        neighbor_position: BlockPos,
        neighbor_state_id: BlockStateId,
        flags: BlockFlags,
        /// Vanilla `ShapeUpdate.updateLimit`: the limit of the write this update may make.
        update_limit: i32,
    },
}

impl UpdateKind {
    const fn position(&self) -> &BlockPos {
        match self {
            Self::Neighbor { position, .. }
            | Self::Full { position, .. }
            | Self::Shape { position, .. } => position,
        }
    }
}

struct QueuedUpdate<W> {
    world: W,
    kind: UpdateKind,
}

/// The running chain of one world: vanilla `CollectingNeighborUpdater`'s stack, the entries
/// added in this layer (`staged`) and its `count`.
struct UpdateStack<W> {
    world_key: u64,
    remaining: Vec<QueuedUpdate<W>>,
    staged: Vec<QueuedUpdate<W>>,
    /// Entries submitted since the chain began, skipped ones included.
    count: u64,
    /// Negative: no limit.
    limit: i32,
}

impl<W: Clone> UpdateStack<W> {
    const fn new(world_key: u64, limit: i32) -> Self {
        Self {
            world_key,
            remaining: Vec::new(),
            staged: Vec::new(),
            count: 0,
            limit,
        }
    }

    /// Vanilla `addAndRun` without the run: `kinds` are one entry, submitted for `at`.
    fn add(&mut self, world: &W, at: &BlockPos, kinds: impl Iterator<Item = UpdateKind>) {
        let limit = u64::try_from(self.limit).ok();
        let too_many = limit.is_some_and(|limit| self.count >= limit);
        self.count += 1;
        let first_skipped = too_many && limit == Some(self.count - 1);
        if !too_many {
            self.staged.extend(kinds.map(|kind| QueuedUpdate {
                world: world.clone(),
                kind,
            }));
        } else if first_skipped {
            error!(
                "Too many chained neighbor updates. Skipping the rest. First skipped position: {}, {}, {}",
                at.0.x, at.0.y, at.0.z
            );
        }
        #[cfg(test)]
        tests::note_entry(!too_many, first_skipped.then_some(at));
    }

    fn promote_staged(&mut self) {
        // pass in newly submitted updates to be run before older siblings
        self.remaining.extend(self.staged.drain(..).rev());
    }
}

type Chains<W> = RefCell<Vec<UpdateStack<W>>>;

/// How chains of one kind of world run: where they live and how an update is executed.
struct Driver<W: 'static> {
    chains: &'static LocalKey<Chains<W>>,
    execute: fn(QueuedUpdate<W>),
    safe_point: fn(),
    /// Runs when a chain starts or ends on this thread.
    chain_edge: fn(),
}

// allow each Rayon worker to drain its cascade
thread_local! {
    static CHAINS: Chains<Arc<World>> = const { RefCell::new(Vec::new()) };
    /// The last chunk an update of this thread's chains found owned by the running region (or
    /// borrowed by the running chain), as (world, chunk).
    static OWNED_CHUNK: Cell<Option<(u64, Vector2<i32>)>> = const { Cell::new(None) };
    /// The `updateLimit` that shape updates submitted now get.
    static SHAPE_UPDATE_LIMIT: Cell<i32> = const { Cell::new(DEFAULT_UPDATE_LIMIT) };
    /// The `updateLimit` of the next block write (`World::on_block_state_set`) on this thread,
    /// set by a shape update for the write it makes.
    static WRITE_UPDATE_LIMIT: Cell<Option<i32>> = const { Cell::new(None) };
}

/// Restores [`SHAPE_UPDATE_LIMIT`] when a scope ends or unwinds.
struct ShapeLimitScope(i32);

impl Drop for ShapeLimitScope {
    fn drop(&mut self) {
        let _ = SHAPE_UPDATE_LIMIT.try_with(|limit| limit.set(self.0));
    }
}

/// Runs `f` with shape updates submitted at `limit` (vanilla passes `updateLimit - 1` of a
/// write to the shape updates it causes).
pub(super) fn with_shape_update_limit<R>(limit: i32, f: impl FnOnce() -> R) -> R {
    let _scope = ShapeLimitScope(SHAPE_UPDATE_LIMIT.replace(limit));
    f()
}

/// The `updateLimit` of the write that is starting: the one a shape update set for it, else
/// vanilla's default (a plain `setBlock`).
pub(super) fn take_write_update_limit() -> i32 {
    WRITE_UPDATE_LIMIT.take().unwrap_or(DEFAULT_UPDATE_LIMIT)
}

/// Like [`take_write_update_limit`], for a caller that writes later: it puts the limit back
/// with [`set_write_update_limit`] right before its write.
pub(super) fn take_pending_write_update_limit() -> Option<i32> {
    WRITE_UPDATE_LIMIT.take()
}

pub(super) fn set_write_update_limit(limit: Option<i32>) {
    WRITE_UPDATE_LIMIT.set(limit);
}

/// Clears the limit a shape update set for its write, if the write did not take it.
struct WriteLimitScope;

impl Drop for WriteLimitScope {
    fn drop(&mut self) {
        let _ = WRITE_UPDATE_LIMIT.try_with(Cell::take);
    }
}

/// Runs the write of a shape update (`Block.updateOrDestroy`) at `limit`.
pub(super) fn write_at_update_limit<R>(limit: i32, write: impl FnOnce() -> R) -> R {
    let _scope = WriteLimitScope;
    WRITE_UPDATE_LIMIT.set(Some(limit));
    write()
}

const WORLD_DRIVER: Driver<Arc<World>> = Driver {
    chains: &CHAINS,
    execute,
    safe_point,
    chain_edge: forget_owned_chunk,
};

/// Ends the chain at `index` (and any chain above it) when the run ends or unwinds.
struct ChainGuard<W: 'static> {
    chains: &'static LocalKey<Chains<W>>,
    index: usize,
    chain_edge: fn(),
}

impl<W: 'static> Drop for ChainGuard<W> {
    fn drop(&mut self) {
        let _ = self.chains.try_with(|chains| {
            if let Ok(mut chains) = chains.try_borrow_mut() {
                chains.truncate(self.index);
            }
        });
        (self.chain_edge)();
    }
}

/// What [`OWNED_CHUNK`] says holds only for the region element and the borrows of the chain
/// that cached it: a chain starts and ends without it.
fn forget_owned_chunk() {
    let _ = OWNED_CHUNK.try_with(|owned| owned.set(None));
}

pub(super) fn update_neighbors_at(
    world: &Arc<World>,
    position: &BlockPos,
    source_block: &Block,
    except: Option<BlockDirection>,
) {
    submit(
        world,
        position,
        neighbors_of(*position, source_block.id, except),
    );
}

/// The neighbours of a vanilla `MultiNeighborUpdate`, in `UPDATE_ORDER`.
fn neighbors_of(
    source_position: BlockPos,
    source_block: BlockId,
    except: Option<BlockDirection>,
) -> impl Iterator<Item = UpdateKind> {
    BlockDirection::update_order()
        .into_iter()
        .filter(move |direction| except != Some(*direction))
        .map(move |direction| UpdateKind::Neighbor {
            position: source_position.offset(direction.to_offset()),
            source_position,
            source_block,
            include_fluid: true,
        })
}

pub(super) fn update_neighbor(world: &Arc<World>, position: &BlockPos, source_block: &Block) {
    submit(
        world,
        position,
        std::iter::once(UpdateKind::Neighbor {
            position: *position,
            source_position: *position,
            source_block: source_block.id,
            include_fluid: false,
        }),
    );
}

/// Vanilla `Level.neighborChanged(state, pos, block, orientation, movedByPiston)`: a
/// `FullNeighborUpdate` that carries `state_id`, the state of `position` now.
pub(super) fn neighbor_changed_with_state(
    world: &Arc<World>,
    position: &BlockPos,
    state_id: BlockStateId,
    source_block: &Block,
) {
    submit(
        world,
        position,
        std::iter::once(UpdateKind::Full {
            position: *position,
            state_id,
            source_block: source_block.id,
        }),
    );
}

/// A shape update whose source state is read now (vanilla `level.getBlockState(neighborPos)`
/// in `RedStoneWireBlock.updateIndirectNeighbourShapes`).
pub(super) fn update_shape(
    world: &Arc<World>,
    position: &BlockPos,
    direction: BlockDirection,
    flags: BlockFlags,
) {
    let neighbor_position = position.offset(direction.to_offset());
    let neighbor_state_id = world.get_block_state_id(&neighbor_position);
    update_shape_from(world, position, direction, flags, neighbor_state_id);
}

/// A shape update from the neighbour in `direction`, whose state the caller gives: vanilla
/// `BlockStateBase.updateNeighbourShapes` passes its own state (`this.asState()`) to all six
/// updates, even if an earlier one already changed the block at the source.
pub(super) fn update_shape_from(
    world: &Arc<World>,
    position: &BlockPos,
    direction: BlockDirection,
    flags: BlockFlags,
    neighbor_state_id: BlockStateId,
) {
    let neighbor_position = position.offset(direction.to_offset());
    let update_limit = SHAPE_UPDATE_LIMIT.get();
    submit(
        world,
        position,
        std::iter::once(UpdateKind::Shape {
            position: *position,
            direction,
            neighbor_position,
            neighbor_state_id,
            flags,
            update_limit,
        }),
    );
}

fn submit(world: &Arc<World>, at: &BlockPos, updates: impl Iterator<Item = UpdateKind>) {
    submit_with(
        &WORLD_DRIVER,
        world,
        world.instance_id,
        || world.max_chained_neighbor_updates(),
        at,
        updates,
    );
}

/// Vanilla `addAndRun` on the chain of `world_key`: joins its running chain, or starts one and
/// runs it to the end.
fn submit_with<W: Clone + 'static>(
    driver: &Driver<W>,
    world: &W,
    world_key: u64,
    limit: impl FnOnce() -> i32,
    at: &BlockPos,
    updates: impl Iterator<Item = UpdateKind>,
) {
    let running = driver.chains.with(|chains| {
        chains
            .borrow()
            .iter()
            .rposition(|chain| chain.world_key == world_key)
    });
    if let Some(index) = running {
        driver
            .chains
            .with(|chains| chains.borrow_mut()[index].add(world, at, updates));
        return;
    }

    #[cfg(test)]
    tests::note_chain_start();
    (driver.chain_edge)();
    let mut chain = UpdateStack::new(world_key, limit());
    chain.add(world, at, updates);
    chain.promote_staged();
    let index = driver.chains.with(|chains| {
        let mut chains = chains.borrow_mut();
        chains.push(chain);
        chains.len() - 1
    });
    let _guard = ChainGuard {
        chains: driver.chains,
        index,
        chain_edge: driver.chain_edge,
    };
    run_chain(driver, index);
}

/// Updates between two mid-element safe points of a cascade (FINAL §3.9.5).
const SAFE_POINT_EVERY: u32 = 4096;

fn run_chain<W: Clone>(driver: &Driver<W>, index: usize) {
    let mut since_safe_point = 0;
    while let Some(update) = driver.chains.with(|chains| {
        chains
            .borrow_mut()
            .get_mut(index)
            .and_then(|chain| chain.remaining.pop())
    }) {
        (driver.execute)(update);
        driver.chains.with(|chains| {
            if let Some(chain) = chains.borrow_mut().get_mut(index) {
                chain.promote_staged();
            }
        });
        since_safe_point += 1;
        if since_safe_point == SAFE_POINT_EVERY {
            since_safe_point = 0;
            (driver.safe_point)();
        }
    }
}

fn safe_point() {
    OWNED_CHUNK.set(None);
    // A chain borrowing this region may run between two updates; its own updates run
    // as their own cascade on its thread (`CHAINS` is per thread).
    crate::server::regions::gate::mid_element_safe_point();
}

fn execute(update: QueuedUpdate<Arc<World>>) {
    let QueuedUpdate { world, kind } = update;
    let chunk = kind.position().chunk_position();
    if owned_by_another_region(&world, chunk) {
        // Region scope: the chain reached a chunk another region owns (a plugin's write from a
        // `BlockPhysicsEvent` handler). The update runs with that region borrowed; what it
        // submits stays in this chain.
        #[cfg(test)]
        tests::note_borrowed_update();
        let target = crate::server::regions::access::Target::Chunk(world.clone(), chunk);
        world.cross_region(&[target], || run_update(&world, kind));
        OWNED_CHUNK.set(None);
        return;
    }
    run_update(&world, kind);
}

/// Whether the running region code is about to update a chunk of another region. A chain
/// that holds the main token borrows the chunk's owner instead (and gets `false`); code outside
/// the regions keeps today's behaviour.
fn owned_by_another_region(world: &Arc<World>, chunk: Vector2<i32>) -> bool {
    let Some(regions) = world.regions.get() else {
        return false;
    };
    if !crate::server::regions::access::regions_active()
        || OWNED_CHUNK.get() == Some((world.instance_id, chunk))
    {
        return false;
    }
    if crate::server::regions::access::borrow_chunk_for_current_chain(world, chunk) {
        OWNED_CHUNK.set(Some((world.instance_id, chunk)));
        return false;
    }
    let here = crate::server::regions::region::with_current_in(world.instance_id, |region| {
        region.map(|region| region.id)
    });
    let Some(here) = here else {
        return false;
    };
    match regions.owner_id(chunk) {
        Some(owner) if owner != here => true,
        _ => {
            OWNED_CHUNK.set(Some((world.instance_id, chunk)));
            false
        }
    }
}

fn run_update(world: &Arc<World>, kind: UpdateKind) {
    #[cfg(test)]
    tests::note_applied(world.instance_id, &kind);
    // Shape updates an update submits outside a write get vanilla's default limit.
    with_shape_update_limit(DEFAULT_UPDATE_LIMIT, || run_kind(world, kind));
    // A test's update suppressor throws once the update has run (and submitted what it does).
    #[cfg(test)]
    suppression_tests::after_update(world.instance_id, &kind);
}

fn run_kind(world: &Arc<World>, kind: UpdateKind) {
    match kind {
        UpdateKind::Neighbor {
            position,
            source_position,
            source_block,
            include_fluid,
        } => {
            world.execute_neighbor_update(
                &position,
                &source_position,
                source_block.to_block(),
                include_fluid,
            );
        }
        UpdateKind::Full {
            position,
            state_id,
            source_block,
        } => {
            world.execute_full_neighbor_update(&position, state_id, source_block.to_block());
        }
        UpdateKind::Shape {
            position,
            direction,
            neighbor_position,
            neighbor_state_id,
            flags,
            update_limit,
        } => {
            world.execute_shape_update(
                &position,
                direction,
                &neighbor_position,
                neighbor_state_id,
                flags,
                update_limit,
            );
        }
    }
}

#[cfg(test)]
#[path = "neighbor_updater_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "neighbor_updater_suppression_tests.rs"]
mod suppression_tests;
