//! Folia API phase 2 (`impl_folia2.md`): plugin tasks that the regions run
//! ([`super::plugin_tasks`]).
#![allow(
    clippy::too_many_lines,
    clippy::semicolon_outside_block,
    reason = "scenario tests; a block keeps the clones of one task together"
)]

use std::borrow::Cow;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use pumpkin_config::world::InnerParallelism;
use pumpkin_data::Block;
use pumpkin_data::dimension::Dimension;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;
use rustc_hash::FxHashSet;
use uuid::Uuid;

use super::plugin_tasks::{self, EntitySchedule, Outcome, PluginRun, plugin_call};
use super::region::{self, Region, WorldRegions, with_region};
use super::regionizer::RegionizerConfig;
use super::roots::test_roots::{MAIN_TOKEN_TESTS, roots};
use super::scheduler::LoopConfig;
use super::{borrow, gate};
use crate::entity::decoration::end_crystal::EndCrystalEntity;
use crate::entity::item::ItemEntity;
use crate::entity::{Entity, EntityBase};
use crate::server::Server;
use crate::server::ticker::Ticker;
use crate::world::World;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const A: Vector2<i32> = Vector2::new(0, 0);
const B: Vector2<i32> = Vector2::new(1000, 0);
/// Never loaded: no region owns it.
const NOWHERE: Vector2<i32> = Vector2::new(-5000, 0);

type Log = Arc<Mutex<Vec<String>>>;

fn entries(log: &Log) -> Vec<String> {
    log.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn note(log: &Log, entry: impl Into<String>) {
    log.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(entry.into());
}

/// A task that only writes `name` into `log`.
fn rec(log: &Log, name: &str) -> PluginRun {
    let (log, name) = (log.clone(), name.to_string());
    plugin_call(move |_| {
        note(&log, name.clone());
        Outcome::Ran
    })
}

/// The middle of `chunk` at y 64, moved by `offset` blocks on x.
fn spot(chunk: Vector2<i32>, offset: f64) -> Vector3<f64> {
    Vector3::new(
        f64::from(chunk.x * 16) + 4.5 + offset,
        64.0,
        f64::from(chunk.y * 16) + 8.5,
    )
}

fn block_at(chunk: Vector2<i32>, dx: i32, y: i32) -> BlockPos {
    BlockPos::new(chunk.x * 16 + dx, y, chunk.y * 16 + 8)
}

/// Loads `chunks` empty, forces them and makes their entity chunks live (before regions).
async fn prepare(world: &Arc<World>, chunks: &[Vector2<i32>]) {
    {
        let mut forced = world
            .forced_chunks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for chunk in chunks {
            world.level.loaded_chunks.insert(
                *chunk,
                pumpkin_world::chunk::ChunkData::empty_sync(chunk.x, chunk.y),
            );
            forced.insert(*chunk);
        }
    }
    world.level.mark_chunks_as_newly_watched(chunks);
    for chunk in chunks {
        let entities = world.level.get_entity_chunk(*chunk).await;
        let _ = world.activate_entity_chunk(&entities);
    }
}

/// An end crystal (no gravity, no AI) at `spot(chunk, offset)`.
fn crystal(world: &Arc<World>, chunk: Vector2<i32>, offset: f64) -> Uuid {
    let entity = Entity::new(world.clone(), spot(chunk, offset), &EntityType::END_CRYSTAL);
    let crystal = Arc::new(EndCrystalEntity::new(entity));
    let uuid = crystal.get_entity().entity_uuid;
    world.entities.rcu(|entities| {
        let mut entities = Vec::clone(entities);
        entities.push(crystal.clone());
        entities
    });
    uuid
}

/// A stone block under `position`.
fn floor(world: &Arc<World>, position: Vector3<f64>) {
    let below = BlockPos::new(position.x.floor() as i32, 63, position.z.floor() as i32);
    world.set_block_state(
        &below,
        Block::STONE.default_state.id,
        BlockFlags::NOTIFY_LISTENERS,
    );
}

/// A floating stack of `count` diamonds on a stone floor at `spot(chunk, offset)`.
fn diamonds(world: &Arc<World>, chunk: Vector2<i32>, offset: f64, count: u8) -> Uuid {
    let position = spot(chunk, offset);
    floor(world, position);
    let entity = Entity::new(world.clone(), position, &EntityType::ITEM);
    entity.set_has_no_gravity(true);
    let item = Arc::new(ItemEntity::new(
        entity,
        ItemStack::new(count, &Item::DIAMOND),
    ));
    let uuid = item.get_entity().entity_uuid;
    assert!(world.spawn_entity(item));
    uuid
}

/// Every live diamond item entity of `world`: (UUID, count).
fn diamond_items(world: &World) -> Vec<(Uuid, u8)> {
    world
        .entities
        .load()
        .iter()
        .filter(|entity| !entity.get_entity().is_removed())
        .filter_map(|entity| {
            let item = entity.get_item_entity()?;
            let stack = item
                .get_item_stack()
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            (stack.item.id == Item::DIAMOND.id)
                .then(|| (entity.get_entity().entity_uuid, stack.item_count))
        })
        .collect()
}

/// Moves entity `uuid` of `world` to `position` as a core root that borrowed both regions.
fn move_entity(server: &Arc<Server>, world: &Arc<World>, uuid: Uuid, position: Vector3<f64>) {
    let Some(entity) = world.get_entity_by_uuid(uuid) else {
        panic!("entity {uuid} is not in the world");
    };
    server.plugin_manager.run_as_core_root(server, || {
        World::borrow_for_teleport(&entity, world, position);
        entity.get_entity().teleport(position, None, None, world);
    });
}

fn remove_entity(server: &Arc<Server>, world: &Arc<World>, uuid: Uuid) {
    let Some(entity) = world.get_entity_by_uuid(uuid) else {
        panic!("entity {uuid} is not in the world");
    };
    server
        .plugin_manager
        .run_as_core_root(server, || entity.get_entity().remove());
}

fn loop_config() -> LoopConfig {
    LoopConfig {
        drivers: 2,
        max_compensation: 4,
        inner: InnerParallelism::Budget,
        single_region_lockstep: true,
        force_lockstep: false,
        join_timeout: Duration::from_secs(10),
        tps_source: pumpkin_config::world::PluginTpsSource::MinWithPlayers,
    }
}

fn start_ticker(server: &Arc<Server>) -> std::thread::JoinHandle<()> {
    let server = server.clone();
    std::thread::Builder::new()
        .name("Server-Ticker-test".into())
        .spawn(move || Ticker::run(&server))
        .expect("ticker thread")
}

async fn wait_free(server: &Server, ticks: i32) -> TestResult {
    let start = Instant::now();
    let loops = server.region_loops().ok_or("loops")?;
    while loops.stats().resumes.load(Ordering::Relaxed) == 0 {
        if start.elapsed() > Duration::from_secs(20) {
            return Err("the loops never ran free".into());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let until = server.tick_count.load(Ordering::Relaxed) + ticks;
    while server.tick_count.load(Ordering::Relaxed) < until {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

async fn wait_until(what: &str, mut done: impl FnMut() -> bool) -> TestResult {
    let start = Instant::now();
    while !done() {
        if start.elapsed() > Duration::from_secs(20) {
            return Err(format!("timed out waiting for {what}").into());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok(())
}

/// A server whose overworld has the forced chunks A and B (two regions) and an end crystal at
/// `spot(A, 0)` and `spot(A, 3)`; regions on, test core roots installed. No loops: the tests
/// drive the regions' tick starts by hand ([`round`]).
async fn hand_driven(
    folder: &tempfile::TempDir,
) -> Result<(Arc<Server>, Arc<World>, Uuid, Uuid), Box<dyn std::error::Error>> {
    let server = crate::entity::ai::test_support::server(folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A, B]).await;
    let c1 = crystal(&world, A, 0.0);
    let c2 = crystal(&world, A, 3.0);
    Ok((server, world, c1, c2))
}

/// One tick start of `region`, driven by hand as its loop drives it: the drain, (the packets,)
/// the location phase and the entity phase, as code of `region`. Returns what it logged.
fn round(
    server: &Arc<Server>,
    regions: &Arc<WorldRegions>,
    region: &Arc<Region>,
    log: &Log,
) -> Vec<String> {
    let before = entries(log).len();
    with_region(region, || {
        plugin_tasks::run_execute(regions, region);
        plugin_tasks::run_after_packets(server, regions, region);
    });
    entries(log)[before..].to_vec()
}

/// A task that counts its releases ([`plugin_tasks::PluginCall::release`]).
struct Releasing(Arc<AtomicUsize>);

impl plugin_tasks::PluginCall for Releasing {
    fn call(&mut self, _check: plugin_tasks::Check) -> Outcome {
        panic!("a released task never runs");
    }

    fn release(self: Box<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// The order, the phases and the delays of Folia's region and entity schedulers, with the
/// regions' tick starts driven by hand (no loops): the drain (`execute` tasks, and delayed tasks
/// scheduled from another thread get their deadline there), then the location tasks that are due
/// (same deadline: queue order), then the entity tasks; tasks scheduled by the region's own
/// execute task count the same tick, tasks scheduled by a location task the next one; an entity
/// task follows its entity into another region and counts only the ticks of its scheduler; a
/// removed entity's tasks run their retired task, once, never both; without regions nothing is
/// queued.
#[tokio::test(flavor = "multi_thread")]
async fn plugin_tasks_follow_folias_order_and_delays() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let (server, world, c1, c2) = hand_driven(&folder).await?;
    let log: Log = Arc::default();

    // `global` world: the caller keeps its own scheduler.
    assert!(!plugin_tasks::schedule_location(
        &world,
        A,
        1,
        rec(&log, "no")
    ));
    assert_eq!(
        plugin_tasks::schedule_entity(&server, c1, 1, rec(&log, "no"), Some(rec(&log, "no"))),
        EntitySchedule::NoRegions
    );
    assert_eq!(
        plugin_tasks::schedule_entity(&server, Uuid::new_v4(), 1, rec(&log, "no"), None),
        EntitySchedule::NotFound
    );
    assert_eq!(plugin_tasks::queued(world.instance_id), 0);
    assert_eq!(
        plugin_tasks::owns_area(&world, A, A),
        None,
        "no regions: no answer"
    );

    let regions = world.enable_regions(RegionizerConfig::default())?;
    let a = regions.region_of_chunk(A).ok_or("a")?;
    let b = regions.region_of_chunk(B).ok_or("b")?;
    assert_ne!(a.id, b.id);
    assert!(server.plugin_manager.install_core_roots(roots()));
    let round = |region: &Arc<Region>| round(&server, &regions, region, &log);

    // Off-region (the test thread): d3, x0, d1, d1b, d2 at A; e1 on c1; b1 at B.
    assert_eq!(
        plugin_tasks::owns_area(&world, A, A),
        Some(false),
        "a test thread owns nothing"
    );
    assert!(plugin_tasks::schedule_location(
        &world,
        A,
        3,
        rec(&log, "d3")
    ));
    assert!(plugin_tasks::schedule_location(
        &world,
        A,
        0,
        rec(&log, "x0")
    ));
    assert!(plugin_tasks::schedule_location(
        &world,
        A,
        1,
        rec(&log, "d1")
    ));
    assert!(plugin_tasks::schedule_location(
        &world,
        A,
        1,
        rec(&log, "d1b")
    ));
    assert!(plugin_tasks::schedule_location(
        &world,
        A,
        2,
        rec(&log, "d2")
    ));
    assert_eq!(
        plugin_tasks::schedule_entity(
            &server,
            c1,
            1,
            rec(&log, "e1"),
            Some(rec(&log, "e1-retired"))
        ),
        EntitySchedule::Queued
    );
    assert!(plugin_tasks::schedule_location(
        &world,
        B,
        1,
        rec(&log, "b1")
    ));
    assert_eq!(plugin_tasks::queued(world.instance_id), 6);
    assert_eq!(round(&a), ["x0", "d1", "d1b", "e1"], "tick 1 of A");
    assert_eq!(round(&b), ["b1"], "tick 1 of B");
    assert_eq!(round(&a), ["d2"], "tick 2 of A");
    assert_eq!(round(&b), Vec::<String>::new());
    assert_eq!(round(&a), ["d3"], "tick 3 of A");
    assert_eq!(plugin_tasks::queued(world.instance_id), 0);

    // Scheduled by A's execute task: counted in the same tick (Folia: the drain comes before the
    // region scheduler's tick and the entity schedulers). Ownership as Folia answers it there.
    let owned = Arc::new(Mutex::new(Vec::new()));
    {
        let (log2, world2, server2, owned2) =
            (log.clone(), world.clone(), server.clone(), owned.clone());
        assert!(plugin_tasks::schedule_location(
            &world,
            A,
            0,
            plugin_call(move |_| {
                note(&log2, "x1");
                assert!(plugin_tasks::schedule_location(
                    &world2,
                    A,
                    1,
                    rec(&log2, "n1")
                ));
                assert_eq!(
                    plugin_tasks::schedule_entity(&server2, c1, 1, rec(&log2, "ne"), None),
                    EntitySchedule::Queued
                );
                owned2
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend([
                        plugin_tasks::owns_area(&world2, A, A),
                        plugin_tasks::owns_area(&world2, B, B),
                        plugin_tasks::owns_area(&world2, A, Vector2::new(A.x + 40, A.y)),
                        plugin_tasks::owns_entity(&server2, c1),
                        plugin_tasks::owns_entity(&server2, Uuid::new_v4()),
                    ]);
                Outcome::Ran
            })
        ));
    }
    assert_eq!(
        round(&b),
        Vec::<String>::new(),
        "B does not run A's execute task"
    );
    assert_eq!(round(&a), ["x1", "n1", "ne"], "nested in an execute task");
    assert_eq!(
        *owned.lock().unwrap_or_else(PoisonError::into_inner),
        [Some(true), Some(false), Some(false), Some(true), None],
        "A, B, A..A+40, c1, unknown entity"
    );

    // Scheduled by a location task: from the next tick (Folia: deadline = current tick + delay).
    {
        let (log2, world2) = (log.clone(), world.clone());
        assert!(plugin_tasks::schedule_location(
            &world,
            A,
            1,
            plugin_call(move |_| {
                note(&log2, "l1");
                assert!(plugin_tasks::schedule_location(
                    &world2,
                    A,
                    1,
                    rec(&log2, "l2")
                ));
                Outcome::Ran
            })
        ));
    }
    assert_eq!(round(&a), ["l1"]);
    assert_eq!(round(&a), ["l2"]);

    // A task that panics counts as run; the task after it runs in the same phase. A task the
    // plugin cannot take now (Kept) runs in the next phase.
    let kept_once = Arc::new(AtomicUsize::new(0));
    assert!(plugin_tasks::schedule_location(
        &world,
        A,
        1,
        plugin_call(|_| panic!("a plugin task fails"))
    ));
    assert!(plugin_tasks::schedule_location(
        &world,
        A,
        1,
        rec(&log, "after-panic")
    ));
    {
        let (log2, kept2) = (log.clone(), kept_once);
        assert!(plugin_tasks::schedule_location(
            &world,
            A,
            1,
            plugin_call(move |_| {
                if kept2.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Outcome::Kept;
                }
                note(&log2, "kept");
                Outcome::Ran
            })
        ));
    }
    assert_eq!(round(&a), ["after-panic"]);
    assert_eq!(round(&a), ["kept"], "a kept task runs in the next phase");
    assert_eq!(plugin_tasks::queued(world.instance_id), 0);

    // An entity task follows its entity into B; the tick A no longer owns it does not count.
    assert_eq!(
        plugin_tasks::schedule_entity(&server, c2, 2, rec(&log, "f"), Some(rec(&log, "f-retired"))),
        EntitySchedule::Queued
    );
    assert_eq!(round(&a), Vec::<String>::new(), "f: 1 of 2 in A");
    move_entity(&server, &world, c2, spot(B, 0.0));
    assert_eq!(round(&a), Vec::<String>::new(), "f moved: not A's");
    assert_eq!(round(&b), ["f"], "f: 2 of 2 in B");
    // And back, with B ticking before A this time.
    assert_eq!(
        plugin_tasks::schedule_entity(&server, c2, 1, rec(&log, "g"), None),
        EntitySchedule::Queued
    );
    move_entity(&server, &world, c2, spot(A, 3.0));
    assert_eq!(round(&b), Vec::<String>::new());
    assert_eq!(round(&a), ["g"], "g followed c2 back to A");

    // A removed entity: the retired tasks, once, in Paper's order (executing, then by deadline);
    // never the tasks.
    assert_eq!(
        plugin_tasks::schedule_entity(
            &server,
            c1,
            5,
            rec(&log, "r5"),
            Some(rec(&log, "r5-retired"))
        ),
        EntitySchedule::Queued
    );
    assert_eq!(
        plugin_tasks::schedule_entity(
            &server,
            c1,
            2,
            rec(&log, "r2"),
            Some(rec(&log, "r2-retired"))
        ),
        EntitySchedule::Queued
    );
    assert_eq!(
        plugin_tasks::schedule_entity(&server, c1, 3, rec(&log, "r3"), None),
        EntitySchedule::Queued
    );
    remove_entity(&server, &world, c1);
    assert_eq!(round(&b), Vec::<String>::new(), "B never had c1");
    assert_eq!(round(&a), ["r2-retired", "r5-retired"]);
    for _ in 0..6 {
        assert_eq!(round(&a), Vec::<String>::new());
        assert_eq!(round(&b), Vec::<String>::new());
    }
    assert_eq!(
        plugin_tasks::schedule_entity(&server, c1, 1, rec(&log, "late"), None),
        EntitySchedule::NotFound,
        "a removed entity takes no tasks"
    );
    assert_eq!(plugin_tasks::queued_entity_tasks(), 0);

    let all = entries(&log);
    for never in ["no", "r5", "r2", "r3", "late", "e1-retired", "f-retired"] {
        assert!(
            !all.iter().any(|entry| entry == never),
            "{never} ran: {all:?}"
        );
    }
    plugin_tasks::forget_world(world.instance_id);
    Ok(())
}

/// A location task in a chunk that no region owns holds a footprint ticket for its section
/// ([`plugin_tasks::with_held`]), never runs without an owner, and a world that goes releases
/// its tasks (the plugin forgets them) instead of running them.
#[tokio::test(flavor = "multi_thread")]
async fn unowned_location_tasks_hold_their_section_and_are_released() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let (server, world, _, _) = hand_driven(&folder).await?;
    let regions = world.enable_regions(RegionizerConfig::default())?;
    let a = regions.region_of_chunk(A).ok_or("a")?;
    let log: Log = Arc::default();
    assert!(regions.owner_id(NOWHERE).is_none());

    let forced = FxHashSet::from_iter([A, B]);
    assert!(
        matches!(
            plugin_tasks::with_held(world.instance_id, &forced),
            Cow::Borrowed(_)
        ),
        "no plugin tasks: the forced set itself"
    );
    let released = Arc::new(AtomicUsize::new(0));
    assert!(plugin_tasks::schedule_location(
        &world,
        NOWHERE,
        0,
        Box::new(Releasing(released.clone()))
    ));
    assert!(plugin_tasks::schedule_location(
        &world,
        NOWHERE,
        4,
        Box::new(Releasing(released.clone()))
    ));
    assert!(plugin_tasks::schedule_location(
        &world,
        A,
        9,
        Box::new(Releasing(released.clone()))
    ));
    assert_eq!(round(&server, &regions, &a, &log), Vec::<String>::new());
    let shift = regions.owner_map().section_shift();
    let corner = Vector2::new((NOWHERE.x >> shift) << shift, (NOWHERE.y >> shift) << shift);
    let held = plugin_tasks::with_held(world.instance_id, &forced);
    assert!(
        held.contains(&corner),
        "the section of NOWHERE is held: {held:?}"
    );
    assert!(held.contains(&A) && held.contains(&B));
    drop(held);
    assert_eq!(plugin_tasks::queued(world.instance_id), 3);
    assert_eq!(released.load(Ordering::SeqCst), 0);

    plugin_tasks::forget_world(world.instance_id);
    assert_eq!(
        released.load(Ordering::SeqCst),
        3,
        "every task released once"
    );
    assert_eq!(plugin_tasks::queued(world.instance_id), 0);
    assert!(matches!(
        plugin_tasks::with_held(world.instance_id, &forced),
        Cow::Borrowed(_)
    ));
    Ok(())
}

/// One task run by a region loop: where and how it ran.
#[derive(Clone, Debug)]
struct Run {
    name: String,
    /// The region whose code ran it.
    region: Option<u64>,
    /// That region's tick counter during the run.
    tick: u64,
    /// The chain held the main token.
    mt: bool,
    /// The thread was inside a region element (it must have left it for the core root).
    in_element: bool,
}

type Runs = Arc<Mutex<Vec<Run>>>;

fn runs(log: &Runs) -> Vec<Run> {
    log.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn find(log: &Runs, name: &str) -> Vec<Run> {
    runs(log)
        .into_iter()
        .filter(|run| run.name == name)
        .collect()
}

/// A task as the v0.2 host runs one: the plugin call as a core root
/// ([`crate::plugin::PluginManager::run_plugin_task`]); `body` stands for the plugin's code.
fn task(
    server: &Arc<Server>,
    log: &Runs,
    name: &str,
    body: impl FnOnce() + Send + 'static,
) -> PluginRun {
    let (server, log, name) = (server.clone(), log.clone(), name.to_string());
    let mut body = Some(body);
    plugin_call(move |check| {
        let inner = server.clone();
        let (log, name) = (log.clone(), name.clone());
        let body = &mut body;
        server
            .plugin_manager
            .run_plugin_task(&inner, async move {
                if !check() {
                    return Outcome::Kept;
                }
                let here = region::current_innermost().or_else(region::dispatch_region);
                log.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(Run {
                        name,
                        region: here.as_ref().map(|region| region.id),
                        tick: here.map_or(0, |region| region.region_tick.load(Ordering::Acquire)),
                        mt: borrow::current_chain().is_some(),
                        in_element: gate::in_element(),
                    });
                if let Some(body) = body.take() {
                    body();
                }
                Outcome::Ran
            })
            .unwrap_or(Outcome::Dropped)
    })
}

fn stop_ticker(server: &Arc<Server>, ticker: std::thread::JoinHandle<()>) {
    server.stop();
    ticker.join().expect("the ticker ends");
    assert!(
        server.stop_region_loops().is_empty(),
        "every driver ended in time"
    );
}

/// The gate of Folia API phase 2 on free region loops: region-scheduled block changes and entity
/// tasks run in the region that owns their chunk or entity, in Folia's order and ticks, as core
/// roots (main token held, element left), and moving, splitting and removing item stacks across
/// regions from those tasks keeps every diamond exactly once (golden: the item totals, the item
/// UUIDs and the block states). A task at a chunk without owner gets an owner through its
/// footprint ticket and runs there.
#[tokio::test(flavor = "multi_thread")]
async fn region_loops_run_plugin_tasks_as_core_roots_without_duplicates() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A, B]).await;
    let item1 = diamonds(&world, A, 0.0, 10);
    let item2 = diamonds(&world, A, 3.0, 10);
    let item3 = diamonds(&world, A, 6.0, 10);
    // Where item1 and the split stack go.
    floor(&world, spot(B, 0.0));
    floor(&world, spot(B, 6.0));
    let regions = world.enable_regions(RegionizerConfig::default())?;
    let a = regions.region_of_chunk(A).ok_or("a")?.id;
    let b = regions.region_of_chunk(B).ok_or("b")?.id;
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(loop_config()));
    let ticker = start_ticker(&server);
    wait_free(&server, 5).await?;

    let log: Runs = Arc::default();
    let owned = Arc::new(Mutex::new(Vec::new()));
    let stone = Block::STONE.default_state.id;
    let glass = Block::GLASS.default_state.id;
    let put = |world: &Arc<World>, pos: BlockPos, state| {
        let world = world.clone();
        move || {
            world.set_block_state(&pos, state, BlockFlags::NOTIFY_LISTENERS);
        }
    };

    // Part 1: an execute task at A schedules location tasks on its own region (delays 3, 1, 1,
    // 2), one on B, and an entity task on item1, and checks what it owns.
    {
        let (server2, world2, log2, owned2) =
            (server.clone(), world.clone(), log.clone(), owned.clone());
        assert!(plugin_tasks::schedule_location(
            &world,
            A,
            0,
            task(&server, &log, "x", move || {
                let w = &world2;
                for (name, delay, dx) in [("d3", 3, 3), ("d1", 1, 1), ("d1b", 1, 5), ("d2", 2, 2)] {
                    assert!(plugin_tasks::schedule_location(
                        w,
                        A,
                        delay,
                        task(&server2, &log2, name, put(w, block_at(A, dx, 70), stone)),
                    ));
                }
                // B writes into B and, through its borrow, into A.
                let (wb, wa) = (
                    put(w, block_at(B, 1, 70), glass),
                    put(w, block_at(A, 9, 70), glass),
                );
                assert!(plugin_tasks::schedule_location(
                    w,
                    B,
                    1,
                    task(&server2, &log2, "b1", move || {
                        wb();
                        wa();
                    }),
                ));
                assert_eq!(
                    plugin_tasks::schedule_entity(
                        &server2,
                        item1,
                        1,
                        task(&server2, &log2, "e1", || {}),
                        Some(task(&server2, &log2, "e1-retired", || {})),
                    ),
                    EntitySchedule::Queued
                );
                owned2
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend([
                        plugin_tasks::owns_area(w, A, A),
                        plugin_tasks::owns_area(w, B, B),
                        plugin_tasks::owns_area(w, A, Vector2::new(A.x + 40, A.y)),
                        plugin_tasks::owns_entity(&server2, item1),
                    ]);
            }),
        ));
    }
    wait_until("part 1", || runs(&log).len() >= 7).await?;
    let x = find(&log, "x")[0].clone();
    assert_eq!(x.region, Some(a));
    assert_eq!(
        *owned.lock().unwrap_or_else(PoisonError::into_inner),
        [Some(true), Some(false), Some(false), Some(true)],
        "owns_area(A), owns_area(B), owns_area(A..A+40), owns_entity(item1) in A's task"
    );
    let order: Vec<_> = runs(&log)
        .into_iter()
        .filter(|run| run.region == Some(a))
        .map(|run| run.name)
        .collect();
    assert_eq!(order, ["x", "d1", "d1b", "e1", "d2", "d3"], "A's order");
    for (name, ticks) in [("d1", 0), ("d1b", 0), ("e1", 0), ("d2", 1), ("d3", 2)] {
        assert_eq!(
            find(&log, name)[0].tick,
            x.tick + ticks,
            "{name}: Folia's tick"
        );
    }
    assert_eq!(find(&log, "b1")[0].region, Some(b));
    assert!(find(&log, "e1-retired").is_empty());

    // Part 2: item1 moves to B by its own task and its next task follows it; item2 is removed by
    // a location task before its entity task is due (retired only); item3 is split by a location
    // task into a stack in B; a task on a chunk without owner runs once it has one.
    {
        let (server2, world2, log2) = (server.clone(), world.clone(), log.clone());
        assert_eq!(
            plugin_tasks::schedule_entity(
                &server,
                item1,
                2,
                task(&server, &log, "move", move || {
                    let entity = world2.get_entity_by_uuid(item1).expect("item1");
                    let to = spot(B, 0.0);
                    World::borrow_for_teleport(&entity, &world2, to);
                    entity.get_entity().teleport(to, None, None, &world2);
                    assert_eq!(
                        plugin_tasks::schedule_entity(
                            &server2,
                            item1,
                            1,
                            task(&server2, &log2, "follow", || {}),
                            Some(task(&server2, &log2, "follow-retired", || {})),
                        ),
                        EntitySchedule::Queued
                    );
                }),
                Some(task(&server, &log, "move-retired", || {})),
            ),
            EntitySchedule::Queued
        );
    }
    assert_eq!(
        plugin_tasks::schedule_entity(
            &server,
            item2,
            40,
            task(&server, &log, "doomed", || {}),
            Some(task(&server, &log, "doomed-retired", || {})),
        ),
        EntitySchedule::Queued
    );
    {
        let world2 = world.clone();
        assert!(plugin_tasks::schedule_location(
            &world,
            A,
            1,
            task(&server, &log, "kill", move || {
                world2
                    .get_entity_by_uuid(item2)
                    .expect("item2")
                    .get_entity()
                    .remove();
            }),
        ));
    }
    {
        let world2 = world.clone();
        assert!(plugin_tasks::schedule_location(
            &world,
            A,
            3,
            task(&server, &log, "split", move || {
                let entity = world2.get_entity_by_uuid(item3).expect("item3");
                let item = entity.get_item_entity().expect("an item");
                item.set_item_stack(ItemStack::new(6, &Item::DIAMOND));
                let moved = Entity::new(world2.clone(), spot(B, 6.0), &EntityType::ITEM);
                moved.set_has_no_gravity(true);
                assert!(world2.spawn_entity(Arc::new(ItemEntity::new(
                    moved,
                    ItemStack::new(4, &Item::DIAMOND),
                ))));
            }),
        ));
    }
    let nowhere_runs = Arc::new(AtomicUsize::new(0));
    {
        let runs2 = nowhere_runs.clone();
        assert!(plugin_tasks::schedule_location(
            &world,
            NOWHERE,
            1,
            task(&server, &log, "nowhere", move || {
                runs2.fetch_add(1, Ordering::SeqCst);
            }),
        ));
    }
    wait_until("part 2", || {
        [
            "move",
            "follow",
            "kill",
            "doomed-retired",
            "split",
            "nowhere",
        ]
        .iter()
        .all(|name| !find(&log, name).is_empty())
    })
    .await?;
    // Long enough for "doomed" (40 ticks) had item2 lived.
    let until = server.tick_count.load(Ordering::Relaxed) + 60;
    wait_until("60 more ticks", || {
        server.tick_count.load(Ordering::Relaxed) >= until
    })
    .await?;

    assert_eq!(find(&log, "move")[0].region, Some(a));
    assert_eq!(
        find(&log, "follow")[0].region,
        Some(b),
        "the task followed item1 to B"
    );
    assert_eq!(find(&log, "kill")[0].region, Some(a));
    assert_eq!(find(&log, "split")[0].region, Some(a));
    let nowhere = find(&log, "nowhere")[0].region;
    assert!(
        nowhere.is_some() && nowhere != Some(a) && nowhere != Some(b),
        "the held section got its own owner: {nowhere:?}"
    );
    assert_eq!(
        find(&log, "doomed-retired").len(),
        1,
        "retired exactly once"
    );
    assert_eq!(
        find(&log, "doomed-retired")[0].region,
        Some(a),
        "on the last owner"
    );
    assert!(find(&log, "doomed").is_empty(), "never both");
    for name in ["move-retired", "follow-retired", "e1-retired"] {
        assert!(find(&log, name).is_empty(), "{name}");
    }
    for run in runs(&log) {
        assert!(run.mt, "{}: runs holding the main token", run.name);
        assert!(!run.in_element, "{}: runs outside its element", run.name);
    }
    assert_eq!(nowhere_runs.load(Ordering::SeqCst), 1);
    assert_eq!(plugin_tasks::queued(world.instance_id), 0);
    assert_eq!(plugin_tasks::queued_entity_tasks(), 0);

    // Golden: 30 diamonds, minus item2's 10 (removed), each stack once.
    let items = diamond_items(&world);
    let total: u32 = items.iter().map(|(_, count)| u32::from(*count)).sum();
    assert_eq!(total, 20, "diamonds after the tasks: {items:?}");
    let mut uuids: Vec<_> = items.iter().map(|(uuid, _)| *uuid).collect();
    uuids.sort();
    uuids.dedup();
    assert_eq!(uuids.len(), items.len(), "no stack twice: {items:?}");
    assert_eq!(
        items.len(),
        3,
        "item1, item3 and the split stack: {items:?}"
    );
    assert!(items.contains(&(item1, 10)));
    assert!(items.contains(&(item3, 6)));
    assert!(!items.iter().any(|(uuid, _)| *uuid == item2));
    let item1_chunk = world
        .get_entity_by_uuid(item1)
        .ok_or("item1")?
        .get_entity()
        .chunk_pos
        .load();
    assert_eq!(regions.owner_id(item1_chunk), Some(b), "item1 lives in B");
    for (pos, state) in [
        (block_at(A, 1, 70), stone),
        (block_at(A, 2, 70), stone),
        (block_at(A, 3, 70), stone),
        (block_at(A, 5, 70), stone),
        (block_at(A, 9, 70), glass),
        (block_at(B, 1, 70), glass),
    ] {
        assert_eq!(world.get_block_state_id(&pos), state, "block at {pos:?}");
    }

    stop_ticker(&server, ticker);
    plugin_tasks::forget_world(world.instance_id);
    Ok(())
}
