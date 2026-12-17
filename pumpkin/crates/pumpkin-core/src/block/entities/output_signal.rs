//! Vanilla `BlockEntity.setChanged` -> `Level.updateNeighbourForOutputSignal`, run right away.
//!
//! Inventories mark themselves dirty while they may still hold their item lock and without
//! knowing their world, so a mark only records the position on this thread. The code that
//! changed the container drains the record as soon as no lock is held (after each block entity
//! tick, scheduled block tick, entity tick, player packet batch and console task), so the
//! comparators read the container in the same tick and in the order vanilla does.
//!
//! Threads outside the simulation pool never drain their own record: a Bukkit task runs on the
//! ticker thread before the server tick, a plugin command on a blocking thread. Their marks go to
//! one shared record instead, drained where nothing else ticks: right after the plugin tick-start
//! tasks (Paper `mainThreadHeartbeat`, before the levels tick), after the tick functions and after
//! each console task at the end of the tick.
//!
//! A mark nobody drains keeps its `comparator_dirty` flag, which the end of the block entity
//! phase still flushes ([`World::tick`]), so nothing is lost.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use pumpkin_util::math::position::BlockPos;

use crate::world::World;

/// A thread that never drains (a plugin task, say) drops its record past this; the flags stay.
const MAX_PENDING: usize = 1024;

thread_local! {
    static PENDING: RefCell<Vec<BlockPos>> = const { RefCell::new(Vec::new()) };
    /// Whether this thread drains [`PENDING`] itself (the simulation pool). Test threads keep
    /// their marks too, as before the shared record (the golden builds rely on it), unless they
    /// stand in for a plugin thread (`tests::share_marks_of_this_thread`).
    static DRAINS_HERE: Cell<bool> = const { Cell::new(cfg!(test)) };
    /// Every mark this thread made, also the ones a pending mark absorbed: a hopper tick that
    /// changed a container does not go to sleep.
    static MARK_CALLS: Cell<u64> = const { Cell::new(0) };
}

/// How many marks this thread made so far, see [`MARK_CALLS`].
pub(crate) fn mark_calls() -> u64 {
    MARK_CALLS.get()
}

/// Marks of the threads that do not drain their own record, in mark order.
static SHARED: Mutex<Vec<BlockPos>> = Mutex::new(Vec::new());

/// Lets this thread keep its marks until its own drain. Only for threads that drain after each
/// change (the simulation pool runs every tick phase).
pub fn drain_marks_on_this_thread() {
    DRAINS_HERE.set(true);
}

fn push_capped(pending: &mut Vec<BlockPos>, pos: BlockPos) {
    if pending.len() >= MAX_PENDING {
        pending.clear();
    }
    pending.push(pos);
}

/// Marks the block entity at `pos` as changed for comparators. `flag` is its `comparator_dirty`.
pub fn mark_output_signal_changed(flag: &AtomicBool, pos: BlockPos) {
    // Every container change, before the merge with a pending mark: sleeping hoppers next to
    // it look again.
    pumpkin_util::lith::stamps::bump_block(pos.0.x, pos.0.y, pos.0.z);
    MARK_CALLS.set(MARK_CALLS.get().wrapping_add(1));
    if flag.swap(true, Ordering::Relaxed) {
        // Already waiting: vanilla's second update finds the comparator tick scheduled.
        return;
    }
    if DRAINS_HERE.get() {
        PENDING.with_borrow_mut(|pending| push_capped(pending, pos));
    } else {
        push_capped(
            &mut SHARED.lock().unwrap_or_else(PoisonError::into_inner),
            pos,
        );
    }
}

/// How many marks wait on this thread; see [`move_marks_to_back`].
pub(crate) fn pending_len() -> usize {
    PENDING.with_borrow(Vec::len)
}

/// Moves the marks recorded between `start` and `end` (both from [`pending_len`]) behind the
/// later ones. Paper's hopper signals the destination of a move before its source: the source of
/// a pull after the insert, and the hopper itself (source of a push) only at the end of
/// `tryMoveItems`.
pub(crate) fn move_marks_to_back(start: usize, end: usize) {
    PENDING.with_borrow_mut(|pending| {
        // A cap clear in between makes the indices meaningless: keep the order then.
        if start < end && end <= pending.len() {
            pending[start..].rotate_left(end - start);
        }
    });
}

fn take_pending() -> Option<Vec<BlockPos>> {
    PENDING.with_borrow_mut(|pending| (!pending.is_empty()).then(|| std::mem::take(pending)))
}

fn take_shared() -> Option<Vec<BlockPos>> {
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    (!shared.is_empty()).then(|| std::mem::take(&mut *shared))
}

/// Only tests run several servers in one process: one leaves the shared marks of the others.
/// A server drops a mark none of its worlds has flagged (the block entity is gone, or the end
/// of the block entity phase flushed it).
const KEEP_UNHANDLED: bool = cfg!(test);

/// Drains the shared record through `flush`, which says whether one of its worlds had the mark.
/// Returns whether any mark was sent.
fn drain_shared(mut flush: impl FnMut(&BlockPos) -> bool) -> bool {
    let mut sent = false;
    let mut unhandled = Vec::new();
    while let Some(shared) = take_shared() {
        for pos in shared {
            if flush(&pos) {
                sent = true;
            } else if KEEP_UNHANDLED {
                unhandled.push(pos);
            }
        }
    }
    if !unhandled.is_empty() {
        let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
        unhandled.append(&mut shared);
        unhandled.truncate(MAX_PENDING);
        *shared = unhandled;
    }
    sent
}

impl World {
    /// Sends the output-signal updates marked on this thread, in mark order. Call it only while
    /// no inventory lock is held. Marks of block entities of another world stay flagged.
    ///
    /// Outside the simulation pool (a test, say) this thread's marks are in the shared record,
    /// which it drains as well.
    pub fn flush_output_signal_queue(self: &Arc<Self>) {
        loop {
            let sent = !DRAINS_HERE.get() && drain_shared(|pos| self.flush_output_signal_at(pos));
            if let Some(pending) = take_pending() {
                for pos in pending {
                    self.flush_output_signal_at(&pos);
                }
            } else if !sent {
                return;
            }
        }
    }

    /// Returns whether this world had a pending output-signal update at `pos`.
    fn flush_output_signal_at(self: &Arc<Self>, pos: &BlockPos) -> bool {
        let Some(block_entity) = self.get_block_entity(pos) else {
            return false;
        };
        if !block_entity.is_comparator_dirty() {
            return false;
        }
        block_entity.clear_comparator_dirty();
        if let Some(state_id) = self.get_block_state_id_if_loaded(pos) {
            self.update_neighbour_for_output_signal(pos, state_id.to_block());
        }
        true
    }
}

/// [`World::flush_output_signal_queue`] for code that runs alone and may touch any world.
///
/// Used at tick start, after the tick functions and after each console task. Also drains the
/// shared record of the threads outside the simulation pool (plugin tasks and commands), first.
/// In region scope with lockstep these calls run between passes, while no region ticks. While
/// the regions run on their own loops (S9) a mark whose chunk has an owner goes to that owner
/// as a region task ([`crate::server::regions::tasks`]), which flushes it at the start of its
/// next tick; marks in unowned chunks are flushed here.
pub fn flush_output_signal_queue_in(worlds: &[Arc<World>]) {
    // Per world: whether its regions run on their own loops now (`global`: no regions).
    let free: Vec<bool> = worlds
        .iter()
        .map(|world| {
            world.regions().is_some()
                && world
                    .server
                    .upgrade()
                    .is_some_and(|server| server.regions_free())
        })
        .collect();
    // A mark does not know its world: every world with a flagged block entity there.
    let flush = |pos: &BlockPos| {
        worlds
            .iter()
            .zip(&free)
            .fold(false, |sent, (world, &free)| {
                if free
                    && let Some(regions) = world.regions()
                    && regions.owner_id(pos.chunk_position()).is_some()
                {
                    let (target, at) = (world.clone(), *pos);
                    crate::server::regions::tasks::queue(
                        world.instance_id,
                        pos.chunk_position(),
                        Box::new(move || {
                            target.flush_output_signal_at(&at);
                        }),
                    );
                    return sent;
                }
                world.flush_output_signal_at(pos) | sent
            })
    };
    loop {
        let sent = drain_shared(flush);
        if let Some(pending) = take_pending() {
            for pos in pending {
                flush(&pos);
            }
        } else if !sent {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use pumpkin_data::game_rules::{GameRule, GameRuleValue};
    use pumpkin_data::item::Item;
    use pumpkin_data::item_stack::ItemStack;
    use pumpkin_data::{Block, BlockStateId, dimension::Dimension};
    use pumpkin_inventory::Inventory;
    use pumpkin_util::math::{position::BlockPos, vector2::Vector2};
    use pumpkin_world::world::BlockFlags;

    use crate::{server::Server, world::World};

    /// Makes this test thread behave like a plugin thread outside the simulation pool.
    pub(super) fn share_marks_of_this_thread() {
        super::DRAINS_HERE.set(false);
    }

    fn st(spec: &str) -> BlockStateId {
        let (name, props) = spec.split_once('[').unwrap_or((spec, ""));
        let block =
            Block::from_registry_key(name).unwrap_or_else(|| panic!("unknown block {name}"));
        let mut id = block.default_state.id;
        for pair in props
            .trim_end_matches(']')
            .split(',')
            .filter(|p| !p.is_empty())
        {
            let (key, value) = pair.split_once('=').expect("key=value");
            let property = block
                .parse_property(key, value)
                .unwrap_or_else(|_| panic!("bad property {pair} for {name}"));
            id = block
                .with_property(id, property)
                .unwrap_or_else(|| panic!("bad property {pair} for {name}"));
        }
        id
    }

    fn p(x: i32, y: i32, z: i32) -> BlockPos {
        BlockPos::new(x, y, z)
    }

    /// Like `/setblock ... strict`: no updates, no placement callbacks.
    fn put(world: &Arc<World>, pos: BlockPos, spec: &str) {
        world.set_block_state(
            &pos,
            st(spec),
            BlockFlags::NOTIFY_LISTENERS
                | BlockFlags::UPDATE_KNOWN_SHAPE
                | BlockFlags::SKIP_DROPS
                | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK
                | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK,
        );
    }

    /// Diodes need a floor: without one the first neighbour update pops them off.
    fn stone_floor(world: &Arc<World>) {
        for x in -3..=4 {
            for z in -3..=4 {
                put(world, p(x, 0, z), "stone");
            }
        }
    }

    /// Places a block with its placement callback (and so its block entity) but no neighbour
    /// updates.
    fn place(world: &Arc<World>, pos: BlockPos, spec: &str) {
        world.set_block_state(&pos, st(spec), BlockFlags::NOTIFY_LISTENERS);
        assert_eq!(world.get_block_state_id(&pos), st(spec), "{spec}");
    }

    fn inventory(world: &Arc<World>, pos: BlockPos) -> Arc<dyn Inventory> {
        world
            .get_block_entity(&pos)
            .and_then(super::super::BlockEntity::get_inventory)
            .unwrap_or_else(|| panic!("no inventory at {pos:?}"))
    }

    async fn test_world() -> (tempfile::TempDir, Arc<Server>, Arc<World>) {
        let folder = tempfile::tempdir().expect("temp dir");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("server");
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        for (rule, value) in [
            (GameRule::RandomTickSpeed, GameRuleValue::Int(0)),
            (GameRule::SpawnMobs, GameRuleValue::Bool(false)),
            (GameRule::AdvanceWeather, GameRuleValue::Bool(false)),
        ] {
            assert!(world.set_game_rule(&rule, value));
        }
        {
            let mut forced = world
                .forced_chunks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for cx in -1..=1 {
                for cz in -1..=1 {
                    let chunk = Vector2::new(cx, cz);
                    world
                        .level
                        .loaded_chunks
                        .insert(chunk, pumpkin_world::chunk::ChunkData::empty_sync(cx, cz));
                    forced.insert(chunk);
                }
            }
        }
        (folder, server, world)
    }

    fn step(server: &Arc<Server>, ticks: usize) {
        for _ in 0..ticks {
            server.tick_rate_manager.tick();
            server.tick();
            server.update_tick_times(50_000_000);
        }
    }

    /// VC-3 (a): an item that enters and leaves a chest in one tick. Vanilla `setChanged` on the
    /// insert schedules the comparator (its output differs right then), and in COMPARE mode the
    /// comparator tick updates its front even though the output ends up unchanged, so the quasi
    /// connected piston in front moves.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_item_passing_through_a_chest_in_one_tick_still_ticks_the_comparator() {
        let (_folder, server, world) = test_world().await;
        stone_floor(&world);
        put(&world, p(1, 1, 0), "stone");
        // Block entity tick order: upper hopper, chest, lower hopper.
        place(&world, p(0, 3, 0), "hopper[facing=down]");
        place(&world, p(0, 2, 0), "chest");
        place(&world, p(0, 1, 0), "hopper[facing=down]");
        place(&world, p(1, 2, 0), "comparator[facing=west]");
        put(&world, p(2, 2, 0), "piston[facing=east]");
        put(&world, p(2, 4, 0), "redstone_block");
        inventory(&world, p(0, 3, 0)).set_stack(0, ItemStack::new(1, &Item::STONE));
        world.flush_output_signal_queue();
        world.flush_block_updates();

        step(&server, 5);

        assert!(
            inventory(&world, p(0, 2, 0)).is_empty(),
            "the stone left the chest again"
        );
        assert_eq!(
            inventory(&world, p(0, 1, 0)).get_stack(0).item_count,
            1,
            "the lower hopper pulled the stone"
        );
        assert_ne!(
            world.get_block_state_id(&p(2, 2, 0)),
            st("piston[facing=east]"),
            "the comparator tick updated the piston in front"
        );
        server.shutdown().await;
    }

    /// VC-3 (b): a console `item replace` updates the comparator at once, so it powers in the same
    /// tick as a repeater that sees a redstone block placed by the same console task.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_console_insert_reaches_the_comparator_as_fast_as_a_repeater() {
        let (_folder, server, world) = test_world().await;
        stone_floor(&world);
        place(&world, p(0, 1, 0), "chest");
        place(&world, p(1, 1, 0), "comparator[facing=west]");
        place(&world, p(0, 1, 3), "repeater[facing=west]");
        world.flush_block_updates();
        step(&server, 1);

        let task_world = world.clone();
        server.run_in_tick(move |_| {
            inventory(&task_world, p(0, 1, 0)).set_stack(0, ItemStack::new(64, &Item::COBBLESTONE));
            task_world.set_block_state(&p(-1, 1, 3), st("redstone_block"), BlockFlags::NOTIFY_ALL);
        });
        let powered = |pos: BlockPos, spec: &str| world.get_block_state_id(&pos) == st(spec);
        let mut comparator_tick = None;
        let mut repeater_tick = None;
        for tick in 0..6 {
            step(&server, 1);
            if comparator_tick.is_none()
                && powered(p(1, 1, 0), "comparator[facing=west,powered=true]")
            {
                comparator_tick = Some(tick);
            }
            if repeater_tick.is_none() && powered(p(0, 1, 3), "repeater[facing=west,powered=true]")
            {
                repeater_tick = Some(tick);
            }
        }
        assert!(repeater_tick.is_some(), "the control repeater powered");
        assert_eq!(comparator_tick, repeater_tick);
        server.shutdown().await;
    }

    /// VC-3 (b) live: a Bukkit task runs at tick start on a thread outside the simulation pool
    /// (and its `dispatchCommand` on yet another one), which never drains its own marks. Paper
    /// runs the task in `mainThreadHeartbeat` and `setChanged` schedules the comparator right
    /// there, so it powers in the same tick as a repeater fed by the same task.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_plugin_thread_insert_reaches_the_comparator_as_fast_as_a_repeater() {
        let (_folder, server, world) = test_world().await;
        stone_floor(&world);
        place(&world, p(0, 1, 0), "chest");
        place(&world, p(1, 1, 0), "comparator[facing=west]");
        place(&world, p(0, 1, 3), "repeater[facing=west]");
        world.flush_block_updates();
        step(&server, 1);

        // Like a plugin task (or its command on a blocking thread) before `Server::tick`.
        let task_world = world.clone();
        tokio::task::spawn_blocking(move || {
            share_marks_of_this_thread();
            inventory(&task_world, p(0, 1, 0)).set_stack(0, ItemStack::new(64, &Item::COBBLESTONE));
            task_world.set_block_state(&p(-1, 1, 3), st("redstone_block"), BlockFlags::NOTIFY_ALL);
        })
        .await
        .expect("plugin thread");
        let powered = |pos: BlockPos, spec: &str| world.get_block_state_id(&pos) == st(spec);
        let mut comparator_tick = None;
        let mut repeater_tick = None;
        for tick in 0..6 {
            step(&server, 1);
            if comparator_tick.is_none()
                && powered(p(1, 1, 0), "comparator[facing=west,powered=true]")
            {
                comparator_tick = Some(tick);
            }
            if repeater_tick.is_none() && powered(p(0, 1, 3), "repeater[facing=west,powered=true]")
            {
                repeater_tick = Some(tick);
            }
        }
        assert!(repeater_tick.is_some(), "the control repeater powered");
        assert_eq!(comparator_tick, repeater_tick);
        server.shutdown().await;
    }

    /// VC-2: `updateNeighbourForOutputSignal` walks `Direction.Plane.HORIZONTAL` (N, E, S, W), so
    /// the comparator east of the chest schedules before the one south of it. Each powers a
    /// dropper aimed at one barrel: the east one's diamond lands in slot 0 (v5 #2).
    #[tokio::test(flavor = "multi_thread")]
    async fn output_signal_updates_reach_the_east_comparator_before_the_south_one() {
        let (_folder, server, world) = test_world().await;
        stone_floor(&world);
        place(&world, p(0, 1, 0), "chest");
        place(&world, p(1, 1, 0), "comparator[facing=west]");
        place(&world, p(0, 1, 1), "comparator[facing=north]");
        put(&world, p(2, 1, 0), "stone");
        put(&world, p(0, 1, 2), "stone");
        place(&world, p(2, 1, 1), "dropper[facing=south]");
        place(&world, p(1, 1, 2), "dropper[facing=east]");
        place(&world, p(2, 1, 2), "barrel");
        inventory(&world, p(2, 1, 1)).set_stack(0, ItemStack::new(1, &Item::DIAMOND));
        inventory(&world, p(1, 1, 2)).set_stack(0, ItemStack::new(1, &Item::EMERALD));
        world.flush_output_signal_queue();
        world.flush_block_updates();
        step(&server, 1);

        let task_world = world.clone();
        server.run_in_tick(move |_| {
            inventory(&task_world, p(0, 1, 0)).set_stack(0, ItemStack::new(1, &Item::STONE));
        });
        step(&server, 12);

        let barrel = inventory(&world, p(2, 1, 2));
        assert_eq!(barrel.get_stack(1).item_count, 1, "both droppers fired");
        assert_eq!(barrel.get_stack(0).item.id, Item::DIAMOND.id);
        server.shutdown().await;
    }

    /// Paper `hopperPush` signals only the destination (`HopperBlockEntity.setItem` has no
    /// `setChanged`); the hopper's own comparators first hear of the move in the pull's
    /// `tryMoveInItem` or the final `setChanged`. A hopper that pushes its one item and pulls one
    /// back in the same move therefore never schedules its comparator.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_push_and_a_pull_in_one_move_leave_the_hopper_comparator_alone() {
        let (_folder, server, world) = test_world().await;
        stone_floor(&world);
        put(&world, p(1, 1, 0), "stone");
        place(&world, p(0, 2, 0), "hopper[facing=down]");
        place(&world, p(1, 2, 0), "comparator[facing=west]");
        inventory(&world, p(0, 2, 0)).set_stack(0, ItemStack::new(1, &Item::STONE));
        world.flush_output_signal_queue();
        world.flush_block_updates();
        // Nothing to push into or pull from yet: the comparator settles on the one item.
        step(&server, 4);
        let comparator = world.get_block_state_id(&p(1, 2, 0));
        assert_eq!(comparator, st("comparator[facing=west,powered=true]"));
        assert!(!world.is_block_tick_scheduled(&p(1, 2, 0), &Block::COMPARATOR));

        place(&world, p(0, 1, 0), "chest");
        place(&world, p(0, 3, 0), "chest");
        inventory(&world, p(0, 3, 0)).set_stack(0, ItemStack::new(8, &Item::STONE));
        world.flush_output_signal_queue();
        step(&server, 1);

        assert_eq!(
            inventory(&world, p(0, 1, 0)).get_stack(0).item_count,
            1,
            "pushed"
        );
        assert_eq!(
            inventory(&world, p(0, 3, 0)).get_stack(0).item_count,
            7,
            "pulled"
        );
        assert_eq!(inventory(&world, p(0, 2, 0)).get_stack(0).item_count, 1);
        assert!(
            !world.is_block_tick_scheduled(&p(1, 2, 0), &Block::COMPARATOR),
            "the hopper's comparator never saw it empty"
        );
        server.shutdown().await;
    }

    /// Paper order of `setChanged` in one hopper move: push destination, then (in the pull) the
    /// hopper, then the pull source. Comparator ticks are scheduled in this order.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hopper_move_signals_destinations_before_sources() {
        let (_folder, server, world) = test_world().await;
        place(&world, p(0, 2, 0), "hopper[facing=down]");
        place(&world, p(0, 1, 0), "chest");
        place(&world, p(0, 3, 0), "chest");
        inventory(&world, p(0, 2, 0)).set_stack(0, ItemStack::new(1, &Item::STONE));
        inventory(&world, p(0, 3, 0)).set_stack(0, ItemStack::new(8, &Item::STONE));
        world.flush_output_signal_queue();
        assert_eq!(super::pending_len(), 0);

        // No await in between: the marks stay on this thread.
        let hopper = world.get_block_entity(&p(0, 2, 0)).expect("hopper");
        hopper.tick(&world);
        let order = super::take_pending().unwrap_or_default();
        world.flush_output_signal_queue();

        assert_eq!(order, vec![p(0, 1, 0), p(0, 2, 0), p(0, 3, 0)]);
        server.shutdown().await;
    }

    #[test]
    fn moving_marks_to_back_keeps_the_rest_in_order() {
        let flags: Vec<_> = (0..4).map(|_| AtomicBool::new(false)).collect();
        for (i, flag) in flags.iter().enumerate() {
            super::mark_output_signal_changed(flag, p(i as i32, 0, 0));
        }
        // An already flagged position is not queued twice.
        super::mark_output_signal_changed(&flags[0], p(0, 0, 0));
        super::move_marks_to_back(1, 2);
        super::move_marks_to_back(3, 9);
        assert_eq!(
            super::take_pending(),
            Some(vec![p(0, 0, 0), p(2, 0, 0), p(3, 0, 0), p(1, 0, 0)])
        );
    }
}
