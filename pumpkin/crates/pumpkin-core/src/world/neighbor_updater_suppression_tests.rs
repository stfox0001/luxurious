//! Update suppression and the shape-update `updateLimit` with real blocks, in global and region
//! scope (`neighbor_updater.rs`, `update_suppression.rs`).
//!
//! Vanilla references (26.3 server jar, decompiled): `CollectingNeighborUpdater.runUpdates`
//! (`finally` clears the stack and the staged layer, count 0), `NeighborUpdater.executeUpdate`
//! / `executeShapeUpdate` (a `Throwable` becomes a `ReportedException`),
//! `PacketProcessor.ListenerAndPacket.handle` and `ServerPacketListener.onPacketError` (a game
//! packet's exception is logged and suppressed), `Level.setBlock` (`updateLimit > 0`, shape
//! updates at `updateLimit - 1`), `Block.updateOrDestroy` and `Level.destroyBlock` (the limit
//! passes on to the write), `CarpetBlock.updateShape` (air without support).

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use pumpkin_data::dimension::Dimension;
use pumpkin_data::{Block, BlockDirection, BlockStateId};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_world::world::BlockFlags;

use super::tests::{Recording, record};
use super::{
    CHAINS, ChainGuard, DEFAULT_UPDATE_LIMIT, OWNED_CHUNK, SHAPE_UPDATE_LIMIT, UpdateKind,
    UpdateStack, WORLD_DRIVER, WRITE_UPDATE_LIMIT, forget_owned_chunk, run_chain,
};
use crate::plugin::api::events::block::block_physics::BlockPhysicsEvent;
use crate::plugin::{EventPriority, EventRwHandler};
use crate::server::Server;
use crate::server::regions::borrow::{current_chain, main_token};
use crate::server::regions::gate::{OwnershipChecks, element, with_ownership_checks};
use crate::server::regions::region::with_region;
use crate::server::regions::regionizer::RegionizerConfig;
use crate::server::regions::roots::test_roots::{MAIN_TOKEN_TESTS, roots};
use crate::world::World;
use crate::world::update_suppression::handle_packet_suppressing;
use crate::world::update_suppression::tests::take_suppressed;

/// Something a test does once, right after the first update at a position ran.
type AfterAction = Box<dyn FnOnce()>;

thread_local! {
    /// (world, position) of the update suppressors on this thread; each throws once.
    static SUPPRESSORS: RefCell<Vec<(u64, BlockPos)>> = const { RefCell::new(Vec::new()) };
    /// (world, position, action): runs once after the first update at the position.
    static AFTER_ACTIONS: RefCell<Vec<(u64, BlockPos, AfterAction)>> =
        const { RefCell::new(Vec::new()) };
    /// While `Some`: (source position, source state) of every shape update that ran.
    static SHAPE_SOURCES: RefCell<Option<Vec<(BlockPos, BlockStateId)>>> =
        const { RefCell::new(None) };
}

/// The test's update suppressor: a block whose update throws (vanilla: a `ClassCastException`
/// or `StackOverflowError` in `neighborChanged`), after the update ran. Also runs the tests'
/// after-update actions and records shape-update sources.
pub(super) fn after_update(world: u64, kind: &UpdateKind) {
    let position = kind.position();
    if let UpdateKind::Shape {
        neighbor_position,
        neighbor_state_id,
        ..
    } = kind
    {
        SHAPE_SOURCES.with_borrow_mut(|sources| {
            if let Some(sources) = sources.as_mut() {
                sources.push((*neighbor_position, *neighbor_state_id));
            }
        });
    }
    let action = AFTER_ACTIONS.with_borrow_mut(|actions| {
        actions
            .iter()
            .position(|(w, p, _)| *w == world && p == position)
            .map(|index| actions.remove(index).2)
    });
    if let Some(action) = action {
        action();
    }
    let hit = SUPPRESSORS.with_borrow_mut(|suppressors| {
        suppressors
            .iter()
            .position(|suppressor| *suppressor == (world, *position))
            .map(|index| suppressors.remove(index))
    });
    assert!(hit.is_none(), "update suppressor at {position:?}");
}

const MINE: Vector2<i32> = Vector2::new(0, 0);

fn state(spec: &str) -> BlockStateId {
    let (name, props) = spec.split_once('[').unwrap_or((spec, ""));
    let block = Block::from_registry_key(name).expect("block");
    let mut id = block.default_state.id;
    for pair in props
        .trim_end_matches(']')
        .split(',')
        .filter(|p| !p.is_empty())
    {
        let (key, value) = pair.split_once('=').expect("key=value");
        let property = block.parse_property(key, value).expect("property");
        id = block.with_property(id, property).expect("property");
    }
    id
}

/// Places without updates (vanilla `/setblock ... strict`).
fn strict(world: &Arc<World>, x: i32, y: i32, z: i32, spec: &str) {
    world.set_block_state(
        &BlockPos::new(x, y, z),
        state(spec),
        BlockFlags::NOTIFY_LISTENERS
            | BlockFlags::UPDATE_KNOWN_SHAPE
            | BlockFlags::SKIP_DROPS
            | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK
            | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK,
    );
}

async fn server(
    folder: &tempfile::TempDir,
) -> Result<(Arc<Server>, Arc<World>), Box<dyn std::error::Error>> {
    let server = crate::entity::ai::test_support::server(folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    world.level.loaded_chunks.insert(
        MINE,
        pumpkin_world::chunk::ChunkData::empty_sync(MINE.x, MINE.y),
    );
    Ok((server, world))
}

/// Runs `f` on a thread of its own: in the world's one region (with ownership checks that
/// panic) when `regions`, else in global scope.
async fn run_in_scope<R: Send + 'static>(
    world: &Arc<World>,
    regions: bool,
    f: impl FnOnce() -> R + Send + 'static,
) -> Result<R, Box<dyn std::error::Error>> {
    if !regions {
        return std::thread::spawn(f)
            .join()
            .map_err(|_| "chain thread panicked".into());
    }
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let world_regions = world.enable_regions(RegionizerConfig::default())?;
    let mine = world_regions.region_of_chunk(MINE).ok_or("no region")?;
    let out = Arc::new(Mutex::new(None));
    let region_out = out.clone();
    std::thread::spawn(move || {
        with_ownership_checks(OwnershipChecks::Panic, || {
            element(&mine.gate, || {
                with_region(&mine, || {
                    let result = f();
                    *region_out.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
                });
            });
        });
    })
    .join()
    .map_err(|_| "region thread panicked")?;
    let result = out
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .ok_or("no result")?;
    Ok(result)
}

/// A line of 14 redstone wires with a stale power of 15 on stone, x 1..=14.
fn build_wires(world: &Arc<World>) {
    for x in 1..=14 {
        strict(world, x, 63, 1, "stone");
        strict(
            world,
            x,
            64,
            1,
            "redstone_wire[power=15,east=side,west=side]",
        );
    }
}

fn trigger_wires(world: &Arc<World>) {
    world.set_block_state(
        &BlockPos::new(0, 64, 1),
        state("stone"),
        BlockFlags::NOTIFY_ALL,
    );
}

fn wires(world: &Arc<World>) -> Vec<BlockStateId> {
    (0..=14)
        .map(|x| world.get_block_state_id(&BlockPos::new(x, 64, 1)))
        .collect()
}

/// What a wire chain did: the updates that ran, the wires afterwards, whether the packet was
/// suppressed.
struct WireRun {
    applied: Vec<(char, BlockPos)>,
    wires: Vec<BlockStateId>,
    suppressed: Vec<String>,
}

fn applied(recording: &Recording) -> Vec<(char, BlockPos)> {
    recording
        .applied
        .iter()
        .map(|(_, kind, pos)| (*kind, *pos))
        .collect()
}

/// The wire chain as a player's packet starts it, with a suppressor at `suppressor`.
async fn wire_run(
    regions: bool,
    suppressor: Option<BlockPos>,
) -> Result<WireRun, Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let (_server, world) = server(&folder).await?;
    build_wires(&world);
    let chain_world = world.clone();
    run_in_scope(&world, regions, move || {
        if let Some(position) = suppressor {
            SUPPRESSORS.with_borrow_mut(|s| s.push((chain_world.instance_id, position)));
        }
        let recording = record(|| {
            let handled = handle_packet_suppressing("use_item_on", || trigger_wires(&chain_world));
            assert_eq!(handled.is_none(), suppressor.is_some());
        });
        // Vanilla's `finally`: no chain is left, the limits are back at their defaults.
        assert!(
            CHAINS.with_borrow(Vec::is_empty),
            "a suppressed chain is gone"
        );
        assert_eq!(SHAPE_UPDATE_LIMIT.get(), DEFAULT_UPDATE_LIMIT);
        assert_eq!(WRITE_UPDATE_LIMIT.get(), None);
        assert!(
            SUPPRESSORS.with_borrow(Vec::is_empty),
            "the suppressor threw"
        );
        WireRun {
            applied: applied(&recording),
            wires: wires(&chain_world),
            suppressed: take_suppressed(),
        }
    })
    .await
}

/// A suppressor in the middle of a wire chain started by a packet: the packet is suppressed
/// and logged, the update that threw and everything before it ran (the stone is placed), the
/// rest of the chain is dropped, and nothing is left running. Global and region scope give the
/// same updates and the same wires.
#[tokio::test(flavor = "multi_thread")]
async fn a_suppressor_cuts_the_chain_and_keeps_what_ran() -> Result<(), Box<dyn std::error::Error>>
{
    let full = wire_run(false, None).await?;
    assert!(full.suppressed.is_empty());
    assert!(
        full.applied.len() > 20,
        "a long chain: {}",
        full.applied.len()
    );
    let k = full.applied.len() / 2;
    let position = full.applied[k].1;
    let first = full
        .applied
        .iter()
        .position(|(_, pos)| *pos == position)
        .ok_or("the suppressor's position")?;

    let global = wire_run(false, Some(position)).await?;
    assert_eq!(global.suppressed, vec!["use_item_on".to_owned()]);
    assert_eq!(
        global.applied,
        full.applied[..=first],
        "the updates up to the suppressor, nothing after"
    );
    assert_eq!(global.wires[0], state("stone"), "the packet's write stays");

    let region = wire_run(true, Some(position)).await?;
    assert_eq!(region.suppressed, vec!["use_item_on".to_owned()]);
    assert_eq!(region.applied, global.applied, "region scope: the same cut");
    assert_eq!(region.wires, global.wires, "region scope: the same wires");
    Ok(())
}

/// The height of the carpet column.
const CARPETS: i32 = 40;

/// A column of [`CARPETS`] carpets on one stone, the stone removed by a write at `limit`
/// (`None`: a plain write, vanilla's 512). Returns how many carpets are left.
async fn carpets_left(
    regions: bool,
    limit: Option<i32>,
) -> Result<i32, Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let (_server, world) = server(&folder).await?;
    strict(&world, 2, 63, 2, "stone");
    for y in 64..64 + CARPETS {
        strict(&world, 2, y, 2, "white_carpet");
    }
    let chain_world = world.clone();
    run_in_scope(&world, regions, move || {
        let support = BlockPos::new(2, 63, 2);
        let air = Block::AIR.default_state.id;
        limit.map_or_else(
            || chain_world.set_block_state(&support, air, BlockFlags::NOTIFY_ALL),
            |limit| {
                super::write_at_update_limit(limit, || {
                    chain_world.set_block_state(&support, air, BlockFlags::NOTIFY_ALL)
                })
            },
        );
        assert_eq!(WRITE_UPDATE_LIMIT.get(), None);
        assert_eq!(SHAPE_UPDATE_LIMIT.get(), DEFAULT_UPDATE_LIMIT);
        let carpet = state("white_carpet");
        let left = (64..64 + CARPETS)
            .filter(|y| chain_world.get_block_state_id(&BlockPos::new(2, *y, 2)) == carpet)
            .count();
        // The ones left are the top ones: the cascade stopped, it did not skip.
        let bottom = (64..64 + CARPETS)
            .find(|y| chain_world.get_block_state_id(&BlockPos::new(2, *y, 2)) == carpet);
        if let Some(bottom) = bottom {
            assert_eq!(64 + CARPETS - bottom, i32::try_from(left).unwrap_or(-1));
        }
        i32::try_from(left).unwrap_or(-1)
    })
    .await
}

/// Vanilla's shape-update `updateLimit`: a write at limit L lets a cascade of removals reach L
/// levels (L carpets go, the ones above float), a write at limit 0 sends no shape updates, and a
/// plain write (512) takes the whole column. The vanilla numbers follow from `Level.setBlock`
/// and `Block.updateOrDestroy` (decompiled 26.3): the support's write at L sends shape updates
/// at L - 1, the carpet removed at limit m writes at m and updates the next at m - 1, and the
/// carpet removed at limit 0 sends none. Global and region scope agree.
#[tokio::test(flavor = "multi_thread")]
async fn shape_updates_stop_at_the_update_limit() -> Result<(), Box<dyn std::error::Error>> {
    for regions in [false, true] {
        assert_eq!(carpets_left(regions, None).await?, 0, "regions {regions}");
        assert_eq!(
            carpets_left(regions, Some(DEFAULT_UPDATE_LIMIT)).await?,
            0,
            "regions {regions}"
        );
        for limit in [0, 1, 5, 39, 40] {
            assert_eq!(
                carpets_left(regions, Some(limit)).await?,
                CARPETS - limit,
                "regions {regions}, limit {limit}"
            );
        }
    }
    Ok(())
}

/// The chunk of the second region in the two-region tests, and its first block x.
const THEIRS: Vector2<i32> = Vector2::new(1000, 0);
const THEIRS_X: i32 = 16_000;

/// A plugin's `BlockPhysicsEvent` handler: the first physics event places stone beside the
/// wire line of the other region, so the chain reaches it (as in `neighbor_updater_tests`).
struct Bridge {
    world: Arc<World>,
    done: AtomicBool,
}

impl EventRwHandler<BlockPhysicsEvent> for Bridge {
    fn handle<'a>(
        &'a self,
        _server: &'a Arc<Server>,
        _event: &'a mut BlockPhysicsEvent,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if !self.done.swap(true, Ordering::SeqCst) {
                self.world.set_block_state(
                    &BlockPos::new(THEIRS_X, 64, 1),
                    state("stone"),
                    BlockFlags::NOTIFY_ALL,
                );
            }
        })
    }
}

/// Region scope, two regions: the chain a packet starts in this region reaches the other
/// region's wires (they run with that region borrowed), and an update there throws. The packet
/// is suppressed, and the unwinding leaves nothing of the region machinery behind: no chain, no
/// borrow, the main token free, no cached chunk, and both regions run elements again.
#[tokio::test(flavor = "multi_thread")]
async fn a_suppressor_in_a_borrowed_region_leaves_no_region_state_behind()
-> Result<(), Box<dyn std::error::Error>> {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let (server, world) = server(&folder).await?;
    world.level.loaded_chunks.insert(
        THEIRS,
        pumpkin_world::chunk::ChunkData::empty_sync(THEIRS.x, THEIRS.y),
    );
    server
        .plugin_manager
        .register_blocking::<BlockPhysicsEvent, _>(
            Arc::new(Bridge {
                world: world.clone(),
                done: AtomicBool::new(false),
            }),
            EventPriority::Normal,
            None,
        );
    build_wires(&world);
    for x in 1..=14 {
        strict(&world, THEIRS_X + x, 63, 1, "stone");
        strict(
            &world,
            THEIRS_X + x,
            64,
            1,
            "redstone_wire[power=15,east=side,west=side]",
        );
    }
    let regions = world.enable_regions(RegionizerConfig::default())?;
    assert_eq!(regions.region_count(), 2);
    let mine = regions.region_of_chunk(MINE).ok_or("mine")?;
    let theirs = regions.region_of_chunk(THEIRS).ok_or("theirs")?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    let suppressor = BlockPos::new(THEIRS_X + 7, 64, 1);
    let seen = Arc::new(Mutex::new(None));
    let region_seen = seen.clone();
    let chain_world = world.clone();
    let region = mine.clone();
    std::thread::spawn(move || {
        with_ownership_checks(OwnershipChecks::Panic, || {
            element(&region.gate, || {
                with_region(&region, || {
                    SUPPRESSORS.with_borrow_mut(|s| s.push((chain_world.instance_id, suppressor)));
                    let recording = record(|| {
                        let handled = handle_packet_suppressing("use_item_on", || {
                            trigger_wires(&chain_world);
                        });
                        assert!(handled.is_none(), "the packet is suppressed");
                    });
                    assert!(
                        SUPPRESSORS.with_borrow(Vec::is_empty),
                        "the suppressor threw"
                    );
                    assert!(recording.borrowed > 0, "it threw in a borrowed update");
                    assert_eq!(current_chain(), None, "no chain is left on the thread");
                    assert_eq!(main_token().holder(), None, "the main token is free");
                    assert!(CHAINS.with_borrow(Vec::is_empty), "no neighbour chain");
                    assert_eq!(OWNED_CHUNK.get(), None, "no cached owned chunk");
                    assert_eq!(SHAPE_UPDATE_LIMIT.get(), DEFAULT_UPDATE_LIMIT);
                    assert_eq!(WRITE_UPDATE_LIMIT.get(), None);
                    *region_seen.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(take_suppressed());
                });
            });
        });
    })
    .join()
    .map_err(|_| "region thread panicked")?;
    let suppressed = seen
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .ok_or("no outcome")?;
    assert_eq!(suppressed, vec!["use_item_on".to_owned()]);
    assert_eq!(
        world.get_block_state_id(&BlockPos::new(0, 64, 1)),
        state("stone"),
        "the packet's write stays"
    );

    // Both regions take elements again (a region left borrowed or a gate left closed would
    // block here).
    for (region, x) in [(mine, 3), (theirs, THEIRS_X + 3)] {
        let (done, wait) = std::sync::mpsc::channel();
        let element_world = world.clone();
        std::thread::spawn(move || {
            with_ownership_checks(OwnershipChecks::Panic, || {
                element(&region.gate, || {
                    with_region(&region, || strict(&element_world, x, 66, 1, "stone"));
                });
            });
            let _ = done.send(());
        });
        wait.recv_timeout(Duration::from_secs(30))
            .map_err(|_| "a region stayed blocked after the suppressed packet")?;
        assert_eq!(
            world.get_block_state_id(&BlockPos::new(x, 66, 1)),
            state("stone")
        );
    }
    Ok(())
}

/// Vanilla `BlockStateBase.updateNeighbourShapes`: the six shape updates of a write carry the
/// written state (`this.asState()`), even when the first one, run at once, changed the block at
/// the source before the others were submitted.
#[tokio::test(flavor = "multi_thread")]
async fn shape_updates_carry_the_written_state() -> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let (_server, world) = server(&folder).await?;
    let source = BlockPos::new(3, 64, 3);
    strict(&world, 3, 64, 3, "stone");
    let chain_world = world.clone();
    let sources = run_in_scope(&world, false, move || {
        for direction in BlockDirection::all() {
            let neighbour = source.offset(direction.to_offset());
            let action_world = chain_world.clone();
            let action: AfterAction = Box::new(move || {
                // The first shape update that runs changes the source, as a cascade could.
                if action_world.get_block_state_id(&source) == state("stone") {
                    strict(&action_world, 3, 64, 3, "dirt");
                }
            });
            AFTER_ACTIONS.with_borrow_mut(|actions| {
                actions.push((chain_world.instance_id, neighbour, action));
            });
        }
        SHAPE_SOURCES.set(Some(Vec::new()));
        chain_world.block_registry.update_neighbors(
            &chain_world,
            &source,
            state("stone"),
            BlockFlags::NOTIFY_LISTENERS,
        );
        AFTER_ACTIONS.take();
        SHAPE_SOURCES.take().unwrap_or_default()
    })
    .await?;
    assert_eq!(
        world.get_block_state_id(&source),
        state("dirt"),
        "the first update changed the source"
    );
    assert_eq!(sources.len(), 6, "{sources:?}");
    assert!(
        sources
            .iter()
            .all(|(position, id)| *position == source && *id == state("stone")),
        "every shape update carries the written state: {sources:?}"
    );
    Ok(())
}

/// Queues the output-signal updates of `source` behind a running chain (vanilla: submitted
/// while another update runs), runs `meanwhile` while they wait, then lets the chain run them.
fn output_signal_queued(world: &Arc<World>, source: &BlockPos, meanwhile: impl FnOnce()) {
    let index = CHAINS.with_borrow_mut(|chains| {
        chains.push(UpdateStack::new(world.instance_id, -1));
        chains.len() - 1
    });
    let _guard = ChainGuard {
        chains: &CHAINS,
        index,
        chain_edge: forget_owned_chunk,
    };
    world.update_neighbour_for_output_signal(source, &Block::CHEST);
    CHAINS.with_borrow_mut(|chains| chains[index].promote_staged());
    meanwhile();
    run_chain(&WORLD_DRIVER, index);
}

/// A comparator at 5 64 5 in state `captured` gets an output-signal update from 6 64 5, and is
/// set to `meanwhile` while the update waits. Returns whether the comparator scheduled a tick.
async fn comparator_case(
    regions: bool,
    captured: &'static str,
    meanwhile: &'static str,
) -> Result<bool, Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let (_server, world) = server(&folder).await?;
    strict(&world, 5, 63, 5, "stone");
    strict(&world, 5, 64, 5, captured);
    let chain_world = world.clone();
    run_in_scope(&world, regions, move || {
        let comparator = BlockPos::new(5, 64, 5);
        output_signal_queued(&chain_world, &BlockPos::new(6, 64, 5), || {
            strict(&chain_world, 5, 64, 5, meanwhile);
        });
        assert!(CHAINS.with_borrow(Vec::is_empty));
        chain_world.is_block_tick_scheduled(&comparator, &Block::COMPARATOR)
    })
    .await
}

/// Vanilla `Level.updateNeighbourForOutputSignal` queues a `FullNeighborUpdate` with the
/// comparator's state of that moment, and `ComparatorBlock` decides with it
/// (`checkTickOnNeighbor(level, pos, state)`), after `DiodeBlock.neighborChanged` checked that
/// a comparator is still there. A comparator switched on or off while the update waits is
/// judged by its old state; a replaced one gets nothing. Global and region scope.
#[tokio::test(flavor = "multi_thread")]
async fn a_comparator_update_uses_the_state_captured_when_queued()
-> Result<(), Box<dyn std::error::Error>> {
    for regions in [false, true] {
        assert!(
            !comparator_case(
                regions,
                "comparator[powered=false]",
                "comparator[powered=true]"
            )
            .await?,
            "captured unpowered and unpowered input: no tick (regions {regions})"
        );
        assert!(
            comparator_case(
                regions,
                "comparator[powered=true]",
                "comparator[powered=false]"
            )
            .await?,
            "captured powered without input: a tick (regions {regions})"
        );
        assert!(
            !comparator_case(regions, "comparator[powered=true]", "stone").await?,
            "a replaced comparator gets nothing (regions {regions})"
        );
    }
    Ok(())
}

/// A wire at 8 64 8 with a side connection east, and a wire below that side (9 63 8): written
/// at `limit` without neighbour updates. Returns (an indirect shape update reached 9 63 8, any
/// shape update ran).
async fn wire_write_at(limit: i32) -> Result<(bool, bool), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let (_server, world) = server(&folder).await?;
    strict(&world, 8, 63, 8, "stone");
    strict(&world, 8, 64, 8, "redstone_wire[east=side,power=0]");
    strict(&world, 9, 62, 8, "stone");
    strict(&world, 9, 63, 8, "redstone_wire[west=side]");
    let chain_world = world.clone();
    run_in_scope(&world, false, move || {
        let recording = record(|| {
            super::write_at_update_limit(limit, || {
                chain_world.set_block_state(
                    &BlockPos::new(8, 64, 8),
                    state("redstone_wire[east=side,power=1]"),
                    BlockFlags::NOTIFY_LISTENERS,
                )
            });
        });
        let indirect = recording
            .applied
            .iter()
            .any(|(_, kind, pos)| *kind == 'H' && *pos == BlockPos::new(9, 63, 8));
        let any = recording.applied.iter().any(|(_, kind, _)| *kind == 'H');
        (indirect, any)
    })
    .await
}

/// Vanilla `Level.setBlock`: `updateIndirectNeighbourShapes` (a redstone wire's diagonal shape
/// updates, Pumpkin `prepare`) and `updateNeighbourShapes` both run only when `updateLimit > 0`.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_at_limit_zero_sends_no_indirect_wire_updates()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(wire_write_at(0).await?, (false, false), "limit 0: none");
    assert_eq!(
        wire_write_at(1).await?,
        (true, true),
        "limit 1: the indirect one too"
    );
    Ok(())
}

/// Real packets through `Player::process_inbound_packets`, as a Java client sends them.
mod packets {
    use std::sync::Arc;

    use arc_swap::ArcSwap;
    use pumpkin_data::Block;
    use pumpkin_data::item::Item;
    use pumpkin_data::item_stack::ItemStack;
    use pumpkin_data::packet::CURRENT_MC_VERSION;
    use pumpkin_data::statistic::StatisticCategory;
    use pumpkin_protocol::codec::var_int::VarInt;
    use pumpkin_protocol::java::server::play::{SPlayerAction, SUseItemOn};
    use pumpkin_protocol::{ClientPacket, ConnectionState, MultiVersionJavaPacket, RawPacket};
    use pumpkin_util::GameMode;
    use pumpkin_util::math::position::BlockPos;
    use pumpkin_util::math::vector3::Vector3;
    use uuid::Uuid;

    use super::{
        CHAINS, DEFAULT_UPDATE_LIMIT, SHAPE_UPDATE_LIMIT, SUPPRESSORS, WRITE_UPDATE_LIMIT,
        build_wires, run_in_scope, server, state, strict, take_suppressed,
    };
    use crate::entity::EntityBase;
    use crate::entity::item::ItemEntity;
    use crate::entity::player::Player;
    use crate::net::java::JavaClient;
    use crate::net::java::pending::PendingConnection;
    use crate::net::{ClientPlatform, GameProfile, PacketRateLimiter, PlayerConfig};
    use crate::server::Server;
    use crate::world::World;

    /// A survival Java player in `world` at `position`, connected through an in-memory pipe
    /// (the returned peer end keeps the connection open).
    fn java_player(
        server: &Arc<Server>,
        world: &Arc<World>,
        position: Vector3<f64>,
    ) -> Result<(Arc<Player>, tokio::io::DuplexStream), Box<dyn std::error::Error>> {
        let (transport, peer) = tokio::io::duplex(1 << 20);
        let (read, write) = tokio::io::split(transport);
        let pending = PendingConnection::from_transport(
            Box::new(read),
            Box::new(write),
            "127.0.0.1:25565".parse()?,
            0,
            PacketRateLimiter::new(false, 0.0, 0.0),
            Arc::downgrade(server),
        );
        let profile = GameProfile {
            id: Uuid::new_v4(),
            name: "Suppressor".into(),
            properties: ArcSwap::from_pointee(vec![]),
            profile_actions: None,
        };
        let mut client =
            JavaClient::from_pending(pending, profile.clone(), PlayerConfig::default());
        client.connection_state.store(ConnectionState::Play);
        client.start_outgoing_packet_task();
        let player = Arc::new(Player::new(
            Arc::new(ClientPlatform::Java(client)),
            profile,
            PlayerConfig::default(),
            world,
            GameMode::Survival,
        ));
        world.add_player(&player)?;
        player.get_entity().set_pos(position);
        player.set_client_loaded(true);
        Ok((player, peer))
    }

    fn raw(id: i32, packet: &impl ClientPacket) -> RawPacket {
        let mut payload = Vec::new();
        packet
            .write_packet_data(&mut payload, &CURRENT_MC_VERSION)
            .expect("a serialisable packet");
        RawPacket {
            id,
            payload: payload.into(),
        }
    }

    /// The main hand's item used on the top face of `on`.
    fn use_item_on(sequence: i32, on: BlockPos) -> RawPacket {
        raw(
            SUseItemOn::to_id(CURRENT_MC_VERSION),
            &SUseItemOn {
                hand: VarInt(0),
                position: on,
                face: VarInt(1),
                cursor_pos: Vector3::new(0.5, 1.0, 0.5),
                inside_block: false,
                is_against_world_border: false,
                sequence: VarInt(sequence),
            },
        )
    }

    /// Starts digging `at` (an instant break for a block of hardness 0).
    fn start_digging(sequence: i32, at: BlockPos) -> RawPacket {
        raw(
            SPlayerAction::to_id(CURRENT_MC_VERSION),
            &SPlayerAction {
                status: VarInt(0),
                position: at,
                face: 1,
                sequence: VarInt(sequence),
            },
        )
    }

    /// What the packets did.
    #[derive(Debug, PartialEq, Eq)]
    struct Outcome {
        /// Suppressed packet ids after the two placements, and after the break.
        suppressed: (Vec<String>, Vec<String>),
        /// The blocks the two placements were aimed at, and the broken wire's position.
        placed: (bool, bool, bool),
        stones_left: u8,
        stone_used: i32,
        item_entities: usize,
    }

    async fn run(regions: bool) -> Result<Outcome, Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let (server, world) = server(&folder).await?;
        build_wires(&world);
        strict(&world, 0, 63, 1, "stone");
        strict(&world, 5, 63, 6, "stone");
        let (player, _peer) = java_player(&server, &world, Vector3::new(0.5, 64.0, 3.5))?;
        player
            .inventory()
            .set_slot(0, ItemStack::new(5, &Item::STONE));
        let chain_world = world.clone();
        run_in_scope(&world, regions, move || {
            let world = chain_world;
            let stone_id = i32::from(Item::STONE.id);
            // The first placement's chain throws at the wire at 7 64 1; the second placement
            // (another packet of the same tick) is handled normally.
            SUPPRESSORS.with_borrow_mut(|s| s.push((world.instance_id, BlockPos::new(7, 64, 1))));
            player
                .inbound_packets
                .push(use_item_on(1, BlockPos::new(0, 63, 1)));
            player
                .inbound_packets
                .push(use_item_on(2, BlockPos::new(5, 63, 6)));
            player.process_inbound_packets(&crate::net::InboundBudget::default());
            let after_placing = take_suppressed();
            assert!(CHAINS.with_borrow(Vec::is_empty));
            assert_eq!(SHAPE_UPDATE_LIMIT.get(), DEFAULT_UPDATE_LIMIT);
            assert_eq!(WRITE_UPDATE_LIMIT.get(), None);

            // Breaking the last wire: its neighbour update throws at 13 64 1, so the removal
            // stays and the drop is lost (vanilla `ServerPlayerGameMode.destroyBlock`: the
            // drops come after `removeBlock`).
            player.get_entity().set_pos(Vector3::new(12.5, 64.0, 3.5));
            SUPPRESSORS.with_borrow_mut(|s| s.push((world.instance_id, BlockPos::new(13, 64, 1))));
            player
                .inbound_packets
                .push(start_digging(3, BlockPos::new(14, 64, 1)));
            player.process_inbound_packets(&crate::net::InboundBudget::default());
            let after_breaking = take_suppressed();
            assert!(CHAINS.with_borrow(Vec::is_empty));
            assert!(
                SUPPRESSORS.with_borrow(Vec::is_empty),
                "both suppressors threw"
            );
            let item_entities = world
                .entities
                .load()
                .iter()
                .filter(|entity| entity.cast_any().is::<ItemEntity>())
                .count();
            Outcome {
                suppressed: (after_placing, after_breaking),
                placed: (
                    world.get_block_state_id(&BlockPos::new(0, 64, 1)) == state("stone"),
                    world.get_block_state_id(&BlockPos::new(5, 64, 6)) == state("stone"),
                    world.get_block_state_id(&BlockPos::new(14, 64, 1))
                        == Block::AIR.default_state.id,
                ),
                stones_left: player.inventory().get_slot(0).item_count,
                stone_used: player.get_stat(StatisticCategory::Used, stone_id),
                item_entities,
            }
        })
        .await
    }

    /// Vanilla update suppression through the real packet path, global and region scope: the
    /// placement whose chain throws is logged and suppressed, its block stays but the item is
    /// not used up and no `ITEM_USED` is awarded; the next packet is handled; a break whose
    /// update throws keeps the removal and loses the drop. The connection stays.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_suppressed_packet_keeps_its_writes_and_the_next_packet_runs()
    -> Result<(), Box<dyn std::error::Error>> {
        let use_item_on = SUseItemOn::to_id(CURRENT_MC_VERSION).to_string();
        let digging = SPlayerAction::to_id(CURRENT_MC_VERSION).to_string();
        let expected = Outcome {
            suppressed: (vec![use_item_on], vec![digging]),
            placed: (true, true, true),
            stones_left: 4,
            stone_used: 1,
            item_entities: 0,
        };
        assert_eq!(run(false).await?, expected, "global");
        assert_eq!(run(true).await?, expected, "region scope");
        Ok(())
    }
}
