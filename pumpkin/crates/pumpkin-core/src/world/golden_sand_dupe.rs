//! vpsand: the end portal gravity block duper, tick by tick against vanilla 26.3.
//!
//! The expected numbers come from a local vanilla 26.3 server (frozen, `tick step 1` per tick,
//! the same machine and the same summons; script `pk/g/vpsand/tools/vsand.py`, data
//! `golden/end_portal_sand_duper.vanilla.txt`). Each line of that file is one tick: falling
//! blocks, sand blocks and collected items in the overworld, the same in the End, then the
//! positions of the falling blocks (overworld `|` End) exactly as vanilla printed them.
//!
//! The machine: an end portal at (1, 100, 0) on a stone floor. Sand is summoned every 8 ticks,
//! alternately at an edge of the portal (A: it lands on the floor beside the portal and becomes
//! a block, while its box touches the portal) and right above the portal (B: it lands on the
//! floor inside the portal and breaks into an item). In vanilla both go through the portal as
//! a copy (`teleportCrossDimension`) and the original still lands
//! (`forceTickAfterTeleportToDuplicate`): two sand per input. The copies fall onto the End
//! platform; each new arrival re-creates the platform, which breaks the sand that landed there
//! before into an item. Items are counted and removed after every tick, in both worlds, so
//! none of them can reach a portal.

use super::*;
use crate::entity::{Entity, EntityBase, falling::FallingEntity, item::ItemEntity};
use pumpkin_data::entity::EntityType;
use pumpkin_util::math::vector3::Vector3;
use std::sync::atomic::Ordering;

const TICKS: usize = 100;

/// (tick, x, y, z, motion y), as in `vsand.py`.
const INPUTS: [(usize, f64, f64, f64, f64); 8] = [
    (0, 0.8, 100.05, 0.5, -0.1),
    (8, 1.5, 100.8, 0.5, -0.9),
    (16, 2.2, 100.05, 0.5, -0.1),
    (24, 1.5, 100.8, 0.5, -0.9),
    (32, 1.5, 100.05, -0.2, -0.1),
    (40, 1.5, 100.8, 0.5, -0.9),
    (48, 1.5, 100.05, 1.2, -0.1),
    (56, 1.5, 100.8, 0.5, -0.9),
];
const OW_CELLS: [(i32, i32, i32); 4] = [(0, 100, 0), (2, 100, 0), (1, 100, -1), (1, 100, 1)];

#[derive(Debug, Default, PartialEq)]
struct Row {
    /// Falling blocks, sand blocks in the cells, items collected so far: overworld then End.
    counts: [i64; 6],
    ow_pos: Vec<[f64; 3]>,
    end_pos: Vec<[f64; 3]>,
}

fn sorted(mut positions: Vec<[f64; 3]>) -> Vec<[f64; 3]> {
    positions.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    positions
}

fn parse_positions(text: &str) -> Vec<[f64; 3]> {
    sorted(
        text.split(';')
            .filter(|p| !p.trim().is_empty())
            .map(|p| {
                let v: Vec<f64> = p
                    .split(',')
                    .map(|n| n.trim().parse().expect("a number"))
                    .collect();
                [v[0], v[1], v[2]]
            })
            .collect(),
    )
}

fn vanilla_rows() -> Vec<Row> {
    let text = std::fs::read_to_string(golden_path("end_portal_sand_duper.vanilla"))
        .expect("the vanilla table");
    text.lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let mut parts = line.split('|');
            let counts: Vec<i64> = parts
                .next()
                .expect("counts")
                .split_whitespace()
                .skip(1)
                .map(|n| n.parse().expect("a count"))
                .collect();
            Row {
                counts: counts.try_into().expect("six counts"),
                ow_pos: parse_positions(parts.next().unwrap_or("")),
                end_pos: parse_positions(parts.next().unwrap_or("")),
            }
        })
        .collect()
}

fn summon_sand(world: &Arc<World>, (x, y, z): (f64, f64, f64), motion_y: f64) {
    let entity = Entity::new(
        world.clone(),
        Vector3::new(x, y, z),
        &EntityType::FALLING_BLOCK,
    );
    entity.velocity.store(Vector3::new(0.0, motion_y, 0.0));
    let state = Block::SAND.default_state.id;
    entity
        .data
        .store(i32::from(state.as_u16()), Ordering::Relaxed);
    let falling: Arc<dyn EntityBase> = Arc::new(FallingEntity::new(entity, state));
    assert!(world.spawn_entity(falling), "the summon");
}

fn falling_positions(world: &World) -> Vec<[f64; 3]> {
    sorted(
        world
            .entities
            .load()
            .iter()
            .filter(|e| {
                e.get_entity().entity_type == &EntityType::FALLING_BLOCK
                    && !e.get_entity().is_removed()
            })
            .map(|e| {
                let p = e.get_entity().pos.load();
                [p.x, p.y, p.z]
            })
            .collect(),
    )
}

/// Like vanilla's count and `kill @e[type=item]`.
fn take_items(world: &World) -> i64 {
    let mut total = 0;
    for entity in world.entities.load().iter() {
        if entity.get_entity().is_removed() {
            continue;
        }
        if let Some(item) = entity.cast_any().downcast_ref::<ItemEntity>() {
            let stack = item
                .get_item_stack()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(stack.item == &Item::SAND, "only sand drops");
            total += i64::from(stack.item_count);
            drop(stack);
            entity.get_entity().remove();
        }
    }
    total
}

fn sand_cells(world: &World, cells: impl Iterator<Item = (i32, i32, i32)>) -> i64 {
    cells
        .filter(|&(x, y, z)| {
            let pos = BlockPos::new(x, y, z);
            // A cold End: nothing there before the first trip loads it.
            world.level.is_chunk_loaded(&pos.chunk_position())
                && world.get_block(&pos) == &Block::SAND
        })
        .count() as i64
}

/// Loads (empty) chunks `x` by `z` and keeps them loaded.
fn load_chunk_box(
    world: &World,
    xs: std::ops::RangeInclusive<i32>,
    zs: std::ops::RangeInclusive<i32>,
) {
    let mut forced = world
        .forced_chunks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut chunks = Vec::new();
    for cx in xs {
        for cz in zs.clone() {
            let chunk = Vector2::new(cx, cz);
            world
                .level
                .loaded_chunks
                .insert(chunk, pumpkin_world::chunk::ChunkData::empty_sync(cx, cz));
            forced.insert(chunk);
            chunks.push(chunk);
        }
    }
    world.level.mark_chunks_as_newly_watched(&chunks);
}

/// A ticket like the end portal's at chunk (6, 0).
fn add_portal_like_ticket(world: &World) {
    let mut loading = world
        .level
        .chunk_loading
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    loading.add_ticket(
        Vector2::new(6, 0),
        pumpkin_world::chunk_system::ChunkLoading::FULL_CHUNK_LEVEL - 3,
    );
    loading.send_change();
}

/// Generates chunks `x` by `z` through the chunk system (a ticket like the end portal's, at
/// chunk (6, 0)), waits for them and keeps them loaded and simulated.
async fn generate_chunk_box(
    world: &World,
    xs: std::ops::RangeInclusive<i32>,
    zs: std::ops::RangeInclusive<i32>,
) -> Result<(), Box<dyn std::error::Error>> {
    add_portal_like_ticket(world);
    let chunks: Vec<_> = xs
        .flat_map(|cx| zs.clone().map(move |cz| Vector2::new(cx, cz)))
        .collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while !chunks.iter().all(|c| world.level.is_chunk_loaded(c)) {
        if std::time::Instant::now() > deadline {
            return Err("the End chunks were not generated".into());
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    world
        .forced_chunks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .extend(chunks.iter().copied());
    world.level.mark_chunks_as_newly_watched(&chunks);
    Ok(())
}

/// [`step_in`] for both worlds: free regions tick each world's regions.
fn step_both(server: &Arc<Server>, worlds: &[&Arc<World>], mode: StepMode) {
    if mode == StepMode::Lockstep {
        step(server);
        return;
    }
    let loops = server.region_loops().cloned().unwrap_or_else(|| {
        assert!(server.set_region_loops(manual_loops()));
        server.region_loops().expect("just set").clone()
    });
    loops.resume();
    step(server);
    for world in worlds {
        let regions = world.regions().expect("region scope").clone();
        for region in regions.regions() {
            let outcome = server
                .simulation_pool
                .install(|| world.tick_region_free(server, &regions, &region));
            assert_ne!(
                outcome,
                crate::server::regions::scheduler::FreeTick::Later,
                "region {} could not tick",
                region.id
            );
        }
    }
}

async fn duper_server(
    folder: &tempfile::TempDir,
    allow_nether: bool,
) -> Result<Arc<Server>, Box<dyn std::error::Error>> {
    use pumpkin_config::{AdvancedConfiguration, BasicConfiguration};
    crate::entity::ai::test_support::existing_world(folder)?;
    let mut advanced_config = AdvancedConfiguration::default();
    // Pinned: this test means the global tick, not the default regions mode.
    advanced_config.world.regions.mode = pumpkin_config::world::RegionMode::Global;
    advanced_config.update_checker.enabled = false;
    advanced_config.networking.java.online_mode = false;
    advanced_config.networking.bedrock.enabled = false;
    Ok(Server::new(
        BasicConfiguration {
            default_level_name: folder.path().to_string_lossy().into_owned(),
            allow_nether,
            allow_end: true,
            allow_chat_reports: false,
            ..Default::default()
        },
        advanced_config,
        crate::data::VanillaData::default(),
        Vec::new(),
    )
    .await?)
}

struct Listener<F>(F);

impl<E: crate::plugin::Payload, F: Fn(&mut E) + Send + Sync> crate::plugin::EventRwHandler<E>
    for Listener<F>
{
    fn handle<'a>(
        &'a self,
        _server: &'a Arc<Server>,
        event: &'a mut E,
    ) -> crate::plugin::BoxFuture<'a, ()> {
        Box::pin(async move { (self.0)(event) })
    }
}

/// A plugin that cancels every `EntityPortalEvent` (every trip is refused).
fn cancel_entity_portals(server: &Arc<Server>) {
    use crate::plugin::api::events::{EventPriority, entity::entity_portal::EntityPortalEvent};
    server.plugin_manager.register_blocking(
        Arc::new(Listener(|event: &mut EntityPortalEvent| {
            event.cancelled = true;
        })),
        EventPriority::Normal,
        None,
    );
}

/// sandfix: a plugin that listens to every portal trip and platform but changes nothing (the
/// search then runs the events, which take a plugin root, in the sand's turn).
fn listen_to_portals(server: &Arc<Server>) {
    use crate::plugin::api::events::{
        EventPriority, entity::entity_portal::EntityPortalEvent,
        world::portal_create::PortalCreateEvent,
    };
    server.plugin_manager.register_blocking(
        Arc::new(Listener(|_: &mut EntityPortalEvent| {})),
        EventPriority::Normal,
        None,
    );
    server.plugin_manager.register_blocking(
        Arc::new(Listener(|_: &mut PortalCreateEvent| {})),
        EventPriority::Normal,
        None,
    );
}

/// sandfix: a plugin whose `EntityPortalEvent` handler takes [`SLOW_HANDLER`] (a slow plugin:
/// the destination search stays pending much longer than a free region waits).
const SLOW_HANDLER: std::time::Duration = std::time::Duration::from_millis(1500);

/// An `EntityPortalEvent` handler that waits (asynchronously, as a plugin waiting for I/O).
struct SlowListener;

impl
    crate::plugin::EventRwHandler<
        crate::plugin::api::events::entity::entity_portal::EntityPortalEvent,
    > for SlowListener
{
    fn handle<'a>(
        &'a self,
        _server: &'a Arc<Server>,
        _event: &'a mut crate::plugin::api::events::entity::entity_portal::EntityPortalEvent,
    ) -> crate::plugin::BoxFuture<'a, ()> {
        Box::pin(async move { tokio::time::sleep(SLOW_HANDLER).await })
    }
}

fn slow_portal_listener(server: &Arc<Server>) {
    use crate::plugin::api::events::EventPriority;
    server
        .plugin_manager
        .register_blocking(Arc::new(SlowListener), EventPriority::Normal, None);
}

/// The longest single step of the last [`run_duper_with`] (milliseconds).
static LONGEST_STEP_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How a duper run starts.
#[derive(Clone, Copy, Default)]
struct Setup {
    /// A plugin listens to the portal events without changing anything.
    listen: bool,
    /// A plugin's portal event handler is slow ([`SLOW_HANDLER`]).
    slow: bool,
    /// The End chunks are not generated before the run: the first trip loads them (vanilla
    /// waits for them in the entity's turn).
    cold_end: bool,
    /// A plugin cancels every trip.
    cancel: bool,
}

/// Runs the duper; returns one row per tick.
async fn run_duper(regions: bool, mode: StepMode) -> Result<Vec<Row>, Box<dyn std::error::Error>> {
    run_duper_with(regions, mode, Setup::default()).await
}

async fn run_duper_with(
    regions: bool,
    mode: StepMode,
    setup: Setup,
) -> Result<Vec<Row>, Box<dyn std::error::Error>> {
    // Free loops: the arrivals are core roots that borrow the End region from its (test)
    // driver, as on a real `regions` server; one main token test at a time.
    let _serial = if mode == StepMode::Free {
        Some(
            crate::server::regions::roots::test_roots::MAIN_TOKEN_TESTS
                .lock()
                .await,
        )
    } else {
        None
    };
    let folder = tempfile::tempdir()?;
    let server = duper_server(&folder, false).await?;
    let overworld = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let end = server.get_world_from_dimension(&Dimension::THE_END);
    quiet_rules(&overworld);
    quiet_rules(&end);
    load_chunks(&overworld, 2);
    // The End platform at (100, 48, 0) and around it, generated by the chunk system: the
    // portal ticket of the first trip loads them, and the chunk system would replace hand-made
    // empty chunks with generated ones in the middle of the run.
    if !setup.cold_end {
        generate_chunk_box(&end, 5..=7, -1..=0).await?;
    }
    if setup.cancel {
        cancel_entity_portals(&server);
    }
    if setup.listen {
        listen_to_portals(&server);
    }
    if setup.slow {
        slow_portal_listener(&server);
    }
    if regions {
        enable_one_region(&overworld);
        enable_one_region(&end);
    }
    if mode == StepMode::Free {
        assert!(
            server
                .plugin_manager
                .install_core_roots(crate::server::regions::roots::test_roots::roots())
        );
    }
    fill(&overworld, (-3, 99, -3), (2, 99, 3), "stone");
    put(&overworld, (1, 100, 0), "end_portal");
    overworld.flush_block_updates();
    end.flush_block_updates();

    let worlds = [&overworld, &end];
    let mut rows = Vec::with_capacity(TICKS);
    let (mut ow_items, mut end_items) = (0, 0);
    let free = mode == StepMode::Free;
    // Free loops finish a portal trip on a task: give them time, then keep ticking until the
    // last copy landed.
    // A slow plugin's portal events run one after another (one main-token holder): up to
    // about 40 s more, until every copy landed.
    let ticks = if setup.slow {
        TICKS + 2000
    } else if free {
        TICKS + 60
    } else {
        TICKS
    };
    LONGEST_STEP_MS.store(0, Ordering::Relaxed);
    for tick in 0..ticks {
        for &(at, x, y, z, motion_y) in &INPUTS {
            if at == tick {
                summon_sand(&overworld, (x, y, z), motion_y);
            }
        }
        let started = std::time::Instant::now();
        step_both(&server, &worlds, mode);
        let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        LONGEST_STEP_MS.fetch_max(took, Ordering::Relaxed);
        if free {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        ow_items += take_items(&overworld);
        end_items += take_items(&end);
        let ow_pos = falling_positions(&overworld);
        let end_pos = falling_positions(&end);
        rows.push(Row {
            counts: [
                ow_pos.len() as i64,
                sand_cells(&overworld, OW_CELLS.into_iter()),
                ow_items,
                end_pos.len() as i64,
                sand_cells(&end, (49..54).map(|y| (100, y, 0))),
                end_items,
            ],
            ow_pos,
            end_pos,
        });
        let counts = rows.last().expect("row").counts;
        if setup.slow && tick >= TICKS && counts[3] == 0 && counts[4] + counts[5] == 8 {
            break;
        }
    }
    server.shutdown().await;
    Ok(rows)
}

fn assert_like_vanilla(rows: &[Row], name: &str) {
    let vanilla = vanilla_rows();
    assert_eq!(vanilla.len(), TICKS, "the vanilla table");
    for (tick, (row, expected)) in rows.iter().zip(&vanilla).enumerate() {
        assert_eq!(row, expected, "{name}: first difference after tick {tick}");
    }
    // The table itself: two sand per input (4 blocks + 4 items in the overworld, 7 items and
    // the last block in the End), nothing falling at the end.
    assert_eq!(vanilla[TICKS - 1].counts, [0, 4, 4, 0, 1, 7]);
}

#[tokio::test(flavor = "multi_thread")]
async fn golden_end_portal_sand_duper() -> Result<(), Box<dyn std::error::Error>> {
    let rows = run_duper(false, StepMode::Lockstep).await?;
    assert_like_vanilla(&rows, "global");
    Ok(())
}

/// Lockstep regions (one region per world) give the same ticks as `global`.
#[tokio::test(flavor = "multi_thread")]
async fn region_golden_end_portal_sand_duper() -> Result<(), Box<dyn std::error::Error>> {
    let rows = run_duper(true, StepMode::Lockstep).await?;
    assert_like_vanilla(&rows, "lockstep regions");
    Ok(())
}

/// Free region loops: an end portal trip whose destination is known at once is decided in the
/// sand's turn and the copy enters at the End region's next tick start (sandfix), so both sides
/// are vanilla's tick by tick (before: the copies arrived whenever their task got its core
/// root, and a duper's End side got fewer, bunched arrivals).
#[tokio::test(flavor = "multi_thread")]
async fn region_golden_end_portal_sand_duper_free() -> Result<(), Box<dyn std::error::Error>> {
    let rows = run_duper(true, StepMode::Free).await?;
    assert_like_vanilla(&rows[..TICKS], "free");
    let last = rows.last().expect("rows");
    assert_eq!(last.counts, [0, 4, 4, 0, 1, 7], "free: the yield");
    Ok(())
}

/// The overworld side tick by tick as in vanilla and the final yield; returns the first tick
/// whose End side differs from the vanilla table (vanilla itself waits for the End chunks in
/// the entity's turn, so its table holds for a cold End too).
fn assert_overworld_and_yield(rows: &[Row], name: &str) -> Option<usize> {
    let vanilla = vanilla_rows();
    for (tick, (row, expected)) in rows.iter().zip(&vanilla).enumerate() {
        assert_eq!(
            (&row.counts[..3], &row.ow_pos),
            (&expected.counts[..3], &expected.ow_pos),
            "{name}: overworld after tick {tick}"
        );
    }
    assert_eq!(
        rows.last().expect("rows").counts,
        [0, 4, 4, 0, 1, 7],
        "{name}: the yield"
    );
    rows.iter()
        .zip(&vanilla)
        .position(|(row, expected)| row != expected)
}

/// A cold End: the first trip's search must load the End chunks (`global` only: a world in
/// region scope needs its chunks loaded to start with one region). The server tick waits for
/// them in the entity's turn (no task, no late or reordered copies).
#[tokio::test(flavor = "multi_thread")]
async fn golden_end_portal_sand_duper_cold_end() -> Result<(), Box<dyn std::error::Error>> {
    let setup = Setup {
        cold_end: true,
        ..Setup::default()
    };
    let rows = run_duper_with(false, StepMode::Lockstep, setup).await?;
    if let Some(tick) = assert_overworld_and_yield(&rows, "cold global") {
        tracing::info!("cold global: End side first differs from vanilla after tick {tick}");
    }
    Ok(())
}

/// Vanilla `teleport` never happens when the trip is refused: no copy, the original lands as
/// usual. One sand per input: 4 blocks and 4 items in the overworld, nothing in the End.
fn assert_refused(rows: &[Row], name: &str) {
    let last = rows.last().expect("rows");
    assert_eq!(
        last.counts,
        [0, 4, 4, 0, 0, 0],
        "{name}: one sand per input"
    );
    assert!(
        rows.iter()
            .all(|row| row.counts[3] == 0 && row.end_pos.is_empty()),
        "{name}: nothing reached the End"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn golden_end_portal_sand_duper_cancelled() -> Result<(), Box<dyn std::error::Error>> {
    let setup = Setup {
        cancel: true,
        ..Setup::default()
    };
    let rows = run_duper_with(false, StepMode::Lockstep, setup).await?;
    assert_refused(&rows, "cancelled global");
    // In the server tick the trip is decided in the entity's turn: tick by tick as without
    // the portal's copies (the overworld side of the vanilla table).
    for (tick, (row, expected)) in rows.iter().zip(vanilla_rows()).enumerate() {
        assert_eq!(
            (&row.counts[..3], &row.ow_pos),
            (&expected.counts[..3], &expected.ow_pos),
            "cancelled global: overworld after tick {tick}"
        );
    }
    Ok(())
}

/// sandfix review: with warm End chunks and plugins listening to the portal events, a free
/// region's first poll of the search already runs the events (a plugin root); the region thread
/// must have left its elements for it (`no_element_while_waiting`, a panic with the debug
/// ownership checks). The yield stays vanilla's, and the platform planned for several copies
/// is not broken again (no obsidian item).
#[tokio::test(flavor = "multi_thread")]
async fn region_golden_end_portal_sand_duper_free_with_listeners()
-> Result<(), Box<dyn std::error::Error>> {
    let setup = Setup {
        listen: true,
        ..Setup::default()
    };
    let rows = run_duper_with(true, StepMode::Free, setup).await?;
    let last = rows.last().expect("rows");
    assert_eq!(
        last.counts,
        [0, 4, 4, 0, 1, 7],
        "free with listeners: the yield"
    );
    Ok(())
}

/// sandfix review: a free region never waits for a slow destination search longer than about a
/// tick (Folia's `portalAsync` never blocks a region): with a plugin whose portal handler takes
/// 1.5 s, no step takes that long, and the copies still all arrive (on the task path).
#[tokio::test(flavor = "multi_thread")]
async fn region_golden_end_portal_sand_duper_free_slow_plugin()
-> Result<(), Box<dyn std::error::Error>> {
    let setup = Setup {
        slow: true,
        ..Setup::default()
    };
    // The copies arrive late on tasks: more ticks for them.
    let rows = run_duper_with(true, StepMode::Free, setup).await?;
    let longest = LONGEST_STEP_MS.load(Ordering::Relaxed);
    assert!(
        u128::from(longest) < SLOW_HANDLER.as_millis(),
        "a step waited for the slow plugin: {longest} ms"
    );
    let last = rows.last().expect("rows");
    assert_eq!(&last.counts[..3], &[0, 4, 4], "the overworld side");
    assert_eq!(
        last.counts[4] + last.counts[5],
        8,
        "every copy reached the End"
    );
    Ok(())
}

/// Free region loops: the refusal is only known on the task, after the original landed; the
/// copy is then dropped, never put back next to the landed original.
#[tokio::test(flavor = "multi_thread")]
async fn region_golden_end_portal_sand_duper_free_cancelled()
-> Result<(), Box<dyn std::error::Error>> {
    let setup = Setup {
        cancel: true,
        ..Setup::default()
    };
    let rows = run_duper_with(true, StepMode::Free, setup).await?;
    assert_refused(&rows, "cancelled free");
    Ok(())
}

/// Vanilla `checkInsideBlocks` follows the move: a sand falling 1.64 blocks in one tick
/// through a floorless end portal (inside shape y 0.375..0.75) still enters it, although its
/// box is above the shape before the move and below it after.
#[tokio::test(flavor = "multi_thread")]
async fn golden_fast_falling_block_does_not_skip_the_end_portal()
-> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let server = duper_server(&folder, false).await?;
    let overworld = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let end = server.get_world_from_dimension(&Dimension::THE_END);
    quiet_rules(&overworld);
    quiet_rules(&end);
    load_chunks(&overworld, 2);
    generate_chunk_box(&end, 5..=7, -1..=0).await?;
    put(&overworld, (1, 100, 0), "end_portal");
    overworld.flush_block_updates();
    // y 101.0, motion -1.6: after gravity it moves to 99.36 (box 99.36..100.34).
    summon_sand(&overworld, (1.5, 101.0, 0.5), -1.6);
    step(&server);
    assert!(
        falling_positions(&overworld).is_empty(),
        "the sand went through the portal"
    );
    // The copy keeps its speed (vanilla `Relative.DELTA`): at y 50 it lands on the new
    // platform (y 48) in its first End tick.
    assert_eq!(
        falling_positions(&end).len() as i64 + sand_cells(&end, (49..54).map(|y| (100, y, 0))),
        1,
        "its copy is in the End"
    );
    server.shutdown().await;
    Ok(())
}

/// sandfix: vanilla turns the copy's velocity by the trip's rotation (`Relative.DELTA` with
/// `ROTATE_DELTA`; yaw 0 -> WEST, 90): a sand moving north (-z) into the end portal moves east
/// (+x) in the End, its z kept. Before, the copy kept the overworld direction, so the End
/// side of a duper fed from the side got its blocks on the wrong side of the platform.
async fn copy_velocity(regions: bool, mode: StepMode) -> Result<(), Box<dyn std::error::Error>> {
    let _serial = if mode == StepMode::Free {
        Some(
            crate::server::regions::roots::test_roots::MAIN_TOKEN_TESTS
                .lock()
                .await,
        )
    } else {
        None
    };
    let folder = tempfile::tempdir()?;
    let server = duper_server(&folder, false).await?;
    let overworld = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let end = server.get_world_from_dimension(&Dimension::THE_END);
    quiet_rules(&overworld);
    quiet_rules(&end);
    load_chunks(&overworld, 2);
    generate_chunk_box(&end, 5..=7, -1..=0).await?;
    if regions {
        enable_one_region(&overworld);
        enable_one_region(&end);
    }
    if mode == StepMode::Free {
        assert!(
            server
                .plugin_manager
                .install_core_roots(crate::server::regions::roots::test_roots::roots())
        );
    }
    put(&overworld, (1, 100, 0), "end_portal");
    overworld.flush_block_updates();
    end.flush_block_updates();
    let entity = Entity::new(
        overworld.clone(),
        Vector3::new(1.5, 100.8, 0.5),
        &EntityType::FALLING_BLOCK,
    );
    entity.velocity.store(Vector3::new(0.0, -0.5, -0.3));
    let state = Block::SAND.default_state.id;
    entity
        .data
        .store(i32::from(state.as_u16()), Ordering::Relaxed);
    let falling: Arc<dyn EntityBase> = Arc::new(FallingEntity::new(entity, state));
    assert!(overworld.spawn_entity(falling));
    step_both(&server, &[&overworld, &end], mode);
    let copies = falling_positions(&end);
    let [[x, _, z]] = copies.as_slice() else {
        panic!("one copy in the End: {copies:?}");
    };
    // Turned (0, v, -0.3) -> (0.3, v, 0): one End tick east of (100.5, 50, 0.5).
    assert_eq!(*z, 0.5, "z kept");
    assert!(*x > 100.7, "moved east: {x}");
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn golden_end_portal_turns_the_copy_velocity() -> Result<(), Box<dyn std::error::Error>> {
    copy_velocity(false, StepMode::Lockstep).await
}

#[tokio::test(flavor = "multi_thread")]
async fn region_golden_end_portal_turns_the_copy_velocity_free()
-> Result<(), Box<dyn std::error::Error>> {
    copy_velocity(true, StepMode::Free).await
}

/// A falling block through a Nether portal: vanilla `fromOrToEnd` is false, so the original
/// does not land (no block, no item in the overworld); its copy travels on.
#[tokio::test(flavor = "multi_thread")]
async fn golden_falling_block_through_a_nether_portal_does_not_dupe()
-> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let server = duper_server(&folder, true).await?;
    let overworld = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&overworld);
    load_chunks(&overworld, 2);
    fill(&overworld, (-2, 99, -2), (3, 99, 2), "stone");
    put_strict(&overworld, (1, 100, 0), "nether_portal[axis=x]");
    put_strict(&overworld, (1, 101, 0), "nether_portal[axis=x]");
    overworld.flush_block_updates();
    summon_sand(&overworld, (1.5, 100.6, 0.5), 0.0);
    for _ in 0..10 {
        step(&server);
    }
    assert!(
        falling_positions(&overworld).is_empty(),
        "the original went"
    );
    assert_eq!(take_items(&overworld), 0, "no item");
    assert!(
        (99..=102).all(|y| overworld.get_block(&BlockPos::new(1, y, 0)) != &Block::SAND),
        "no block"
    );
    server.shutdown().await;
    Ok(())
}

// ------------------------------------------------------------------------------------------
// Where a falling block lands: block or item (vanilla run `pk/g/vpsand/tools/vquirks.py`).

/// (x, block in the landing cell at y 100, sand at y 100, sand at y 101, item entities near):
/// sand is summoned at (x + 0.5, 103, 0.5) above a 5 by 5 stone floor at y 99, then 40 ticks
/// run. Vanilla 26.3 gave these. A vine with all five faces does not give way
/// (`VineBlock.canBeReplaced`), two snow layers neither, one does.
const LANDINGS: [(i32, &str, bool, bool, usize); 10] = [
    (10, "torch", false, false, 1),
    (16, "oak_slab[type=bottom]", false, false, 1),
    (
        22,
        "vine[up=true,north=true,east=true,south=true,west=true]",
        false,
        false,
        1,
    ),
    (
        28,
        "vine[up=false,north=true,east=true,south=true,west=true]",
        true,
        false,
        0,
    ),
    (34, "snow[layers=1]", true, false, 0),
    (40, "snow[layers=2]", false, false, 1),
    (46, "short_grass", true, false, 0),
    (52, "glass", false, true, 0),
    (58, "oak_slab[type=top]", false, true, 0),
    (64, "glow_lichen[down=true]", true, false, 0),
];

async fn landings(regions: bool) -> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    quiet_rules(&world);
    load_chunk_box(&world, -1..=4, -1..=0);
    if regions {
        enable_one_region(&world);
    }
    for &(x, cell, ..) in &LANDINGS {
        fill(&world, (x - 2, 99, -2), (x + 2, 99, 2), "stone");
        put(&world, (x, 100, 0), cell);
    }
    world.flush_block_updates();
    for _ in 0..5 {
        step(&server);
    }
    for &(x, ..) in &LANDINGS {
        summon_sand(&world, (f64::from(x) + 0.5, 103.0, 0.5), 0.0);
    }
    for _ in 0..40 {
        step(&server);
    }
    for &(x, cell, at_100, at_101, items) in &LANDINGS {
        let sand = |y| world.get_block(&BlockPos::new(x, y, 0)) == &Block::SAND;
        let centre = Vector3::new(f64::from(x) + 0.5, 100.0, 0.5);
        let near = world
            .entities
            .load()
            .iter()
            .filter(|e| {
                let base = e.get_entity();
                base.entity_type == &EntityType::ITEM
                    && !base.is_removed()
                    && (base.pos.load() - centre).length_squared() <= 2.9 * 2.9
            })
            .count();
        assert_eq!(
            (sand(100), sand(101), near),
            (at_100, at_101, items),
            "sand landing in {cell}"
        );
    }
    assert!(falling_positions(&world).is_empty(), "all landed");
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn golden_falling_block_landings() -> Result<(), Box<dyn std::error::Error>> {
    landings(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn region_golden_falling_block_landings() -> Result<(), Box<dyn std::error::Error>> {
    landings(true).await
}
