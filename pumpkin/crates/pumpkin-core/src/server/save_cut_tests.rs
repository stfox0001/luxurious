//! Tests of the save cut, quit, world unload and stop of region mode (S12).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use pumpkin_config::world::InnerParallelism;
use pumpkin_data::dimension::Dimension;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::{GameMode, Hand};
use tokio_util::task::TaskTracker;
use uuid::Uuid;

use crate::entity::decoration::end_crystal::EndCrystalEntity;
use crate::entity::item::ItemEntity;
use crate::entity::player::simulated_player::SimulatedPlayer;
use crate::entity::{Entity, EntityBase};
use crate::plugin::api::{Context, Plugin, PluginFuture, PluginMetadata};
use crate::plugin::loader::{LoaderError, PluginLoadFuture, PluginLoader, PluginUnloadFuture};
use crate::server::Server;
use crate::server::regions::region::{Region, TickHook};
use crate::server::regions::regionizer::{RegionId, RegionizerConfig};
use crate::server::regions::roots::test_roots::{MAIN_TOKEN_TESTS, roots};
use crate::server::regions::scheduler::LoopConfig;
use crate::server::ticker::Ticker;
use crate::world::World;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const A: Vector2<i32> = Vector2::new(0, 0);
const B: Vector2<i32> = Vector2::new(1000, 0);
const C: Vector2<i32> = Vector2::new(2000, 0);

fn config(join_timeout: Duration) -> LoopConfig {
    LoopConfig {
        drivers: 2,
        max_compensation: 4,
        inner: InnerParallelism::Budget,
        single_region_lockstep: true,
        force_lockstep: false,
        join_timeout,
        tps_source: pumpkin_config::world::PluginTpsSource::MinWithPlayers,
    }
}

/// The middle of `chunk` at y 64, moved by `offset` blocks on x.
fn spot(chunk: Vector2<i32>, offset: f64) -> Vector3<f64> {
    Vector3::new(
        f64::from(chunk.x * 16) + 4.5 + offset,
        64.0,
        f64::from(chunk.y * 16) + 8.5,
    )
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

/// `count` end crystals (no gravity, no AI) in `chunk`.
fn crystals(world: &Arc<World>, chunk: Vector2<i32>, count: usize) -> Vec<Uuid> {
    (0..count)
        .map(|i| {
            let entity = Entity::new(
                world.clone(),
                spot(chunk, i as f64 * 0.5),
                &EntityType::END_CRYSTAL,
            );
            let crystal = Arc::new(EndCrystalEntity::new(entity));
            let uuid = crystal.get_entity().entity_uuid;
            world.entities.rcu(|entities| {
                let mut entities = Vec::clone(entities);
                entities.push(crystal.clone());
                entities
            });
            uuid
        })
        .collect()
}

/// The UUIDs in the in-memory records of `chunks` (what the last save put there).
fn records(world: &World, chunks: &[Vector2<i32>]) -> Vec<Uuid> {
    let mut uuids = Vec::new();
    for chunk in chunks {
        if let Some(chunk) = world.level.get_entity_chunk_sync(chunk) {
            let data = chunk.data.lock().unwrap_or_else(PoisonError::into_inner);
            uuids.extend(data.iter().filter_map(|record| record.get_uuid("UUID")));
        }
    }
    uuids
}

/// The UUIDs saved in `chunks` on disk (a fresh server's first load).
async fn saved(world: &World, chunks: &[Vector2<i32>]) -> Vec<Uuid> {
    let mut uuids = Vec::new();
    for chunk in chunks {
        let chunk = world.level.get_entity_chunk(*chunk).await;
        let data = chunk.data.lock().unwrap_or_else(PoisonError::into_inner);
        uuids.extend(data.iter().filter_map(|record| record.get_uuid("UUID")));
    }
    uuids
}

/// Every one of `ours` is in `seen` exactly once.
fn assert_once(seen: &[Uuid], ours: &[Uuid], what: &str) {
    for uuid in ours {
        let count = seen.iter().filter(|seen| *seen == uuid).count();
        assert_eq!(count, 1, "{what}: entity {uuid} saved {count} times");
    }
}

fn start_ticker(server: &Arc<Server>) -> std::thread::JoinHandle<()> {
    let server = server.clone();
    std::thread::Builder::new()
        .name("Server-Ticker-test".into())
        .spawn(move || Ticker::run(&server))
        .expect("ticker thread")
}

/// Waits until the loops ran free and `ticks` more G ticks passed.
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

async fn close_levels(server: &Server) {
    for world in server.worlds.load().iter() {
        world.level.shutdown().await;
    }
}

/// Clears the process-wide shutdown state of a test, also when it fails.
struct ShutdownStateGuard;

impl Drop for ShutdownStateGuard {
    fn drop(&mut self) {
        super::clear_excluded();
    }
}

/// One teleport of a random crystal to a random spot of `spots` (a world and a chunk), as a
/// core root that borrows both regions first: inside a world a teleport, across worlds a
/// `change_world` (a copy with the same UUID).
fn churn_once(server: &Arc<Server>, spots: &[(Arc<World>, Vector2<i32>)], seed: &mut u64) {
    let mut next = |below: usize| {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        usize::try_from(*seed % below as u64).unwrap_or(0)
    };
    let (from, _) = &spots[next(spots.len())];
    let list: Vec<_> = from
        .entities
        .load()
        .iter()
        .filter(|entity| {
            entity.get_entity().entity_type.id == EntityType::END_CRYSTAL.id
                && !entity.get_entity().is_removed()
        })
        .cloned()
        .collect();
    if list.is_empty() {
        return;
    }
    let entity = list[next(list.len())].clone();
    let (to, chunk) = &spots[next(spots.len())];
    let position = spot(*chunk, next(8) as f64 * 0.5);
    server.plugin_manager.run_as_core_root(server, || {
        World::borrow_for_teleport(&entity, to, position);
        let base = entity.get_entity();
        if base.is_removed() || !Arc::ptr_eq(&base.world.load_full(), from) {
            return;
        }
        if Arc::ptr_eq(from, to) {
            base.teleport(position, None, None, to);
        } else {
            base.change_world(position, None, None, to);
        }
    });
}

/// Teleports entity `uuid` of `world` to `chunk` as a core root that borrowed both regions.
async fn move_to(
    server: &Arc<Server>,
    world: &Arc<World>,
    uuid: Uuid,
    chunk: Vector2<i32>,
) -> TestResult {
    let entity = world
        .entities
        .load()
        .iter()
        .find(|entity| entity.get_entity().entity_uuid == uuid)
        .cloned()
        .ok_or("no such entity")?;
    let (server, world) = (server.clone(), world.clone());
    tokio::task::spawn_blocking(move || {
        let position = spot(chunk, 0.25);
        server.plugin_manager.run_as_core_root(&server, || {
            World::borrow_for_teleport(&entity, &world, position);
            entity.get_entity().teleport(position, None, None, &world);
        });
    })
    .await?;
    Ok(())
}

/// A thread that holds the main token and has borrowed `chunk` of `world` until `release` is
/// set (at most 10 s); `held` is set once it has.
fn stuck_chain(
    server: &Arc<Server>,
    world: &Arc<World>,
    chunk: Vector2<i32>,
    held: &Arc<AtomicBool>,
    release: &Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    stuck_chain_for(server, world, chunk, held, release, Duration::from_secs(10))
}

/// [`stuck_chain`] that holds at most `cap`.
fn stuck_chain_for(
    server: &Arc<Server>,
    world: &Arc<World>,
    chunk: Vector2<i32>,
    held: &Arc<AtomicBool>,
    release: &Arc<AtomicBool>,
    cap: Duration,
) -> std::thread::JoinHandle<()> {
    let (server, world, held, release) =
        (server.clone(), world.clone(), held.clone(), release.clone());
    std::thread::spawn(move || {
        server.plugin_manager.run_as_core_root(&server, || {
            let _ = crate::server::regions::access::ensure(
                crate::server::regions::access::Target::Chunk(world, chunk),
                crate::server::regions::access::Access::Write,
            );
            held.store(true, Ordering::Release);
            let start = Instant::now();
            while !release.load(Ordering::Acquire) && start.elapsed() < cap {
                std::thread::sleep(Duration::from_millis(5));
            }
        });
    })
}

async fn wait_for(flag: &AtomicBool, what: &str) -> TestResult {
    let start = Instant::now();
    while !flag.load(Ordering::Acquire) {
        if start.elapsed() > Duration::from_secs(20) {
            return Err(format!("timed out: {what}").into());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok(())
}

/// FINAL §5 S12: saves during teleport spam inside a world and across worlds, with three free
/// regions in two worlds. After every `save-all` each entity is in exactly one chunk's
/// records of one world (no copy, none lost across a border or a world change). Then the
/// server stops while the spam goes on: the drivers join, the final cut saves, and a new server
/// on the same folder loads every entity exactly once.
#[tokio::test(flavor = "multi_thread")]
async fn saves_during_cross_world_churn_write_each_entity_once() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let overworld = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let extra = server.create_world("extra".to_string(), Dimension::OVERWORLD);
    prepare(&overworld, &[A, B]).await;
    prepare(&extra, &[C]).await;
    let mut ours = crystals(&overworld, A, 12);
    ours.extend(crystals(&overworld, B, 12));
    ours.extend(crystals(&extra, C, 12));
    overworld.enable_regions(RegionizerConfig::default())?;
    extra.enable_regions(RegionizerConfig::default())?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(config(Duration::from_secs(10))));
    assert!(server.saves_take_cut());

    let ticker = start_ticker(&server);
    wait_free(&server, 5).await?;

    let spots = vec![
        (overworld.clone(), A),
        (overworld.clone(), B),
        (extra.clone(), C),
    ];
    let stop = Arc::new(AtomicBool::new(false));
    let churned = Arc::new(AtomicU64::new(0));
    let churn = {
        let (server, stop, churned) = (server.clone(), stop.clone(), churned.clone());
        std::thread::spawn(move || {
            let mut seed = 0x9E37_79B9_7F4A_7C15u64;
            while !stop.load(Ordering::Acquire) {
                churn_once(&server, &spots, &mut seed);
                churned.fetch_add(1, Ordering::Relaxed);
            }
        })
    };

    for round in 0..8 {
        server.save_all().await?;
        let mut seen = records(&overworld, &[A, B]);
        seen.extend(records(&extra, &[C]));
        assert_once(&seen, &ours, &format!("save {round}"));
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(churned.load(Ordering::Relaxed) > 0, "the spam ran");

    // Stop during the spam.
    crate::shutdown_server(&server, Some(ticker), &TaskTracker::new()).await;
    stop.store(true, Ordering::Release);
    churn.join().map_err(|_| "the spam thread panicked")?;
    let steps = crate::shutdown_steps(&server);
    assert!(steps.contains(&"region loops stopped"), "{steps:?}");
    assert!(steps.contains(&"worlds saved"), "{steps:?}");
    assert_eq!(server.region_loops().map(|loops| loops.drivers()), Some(0));

    let second = crate::entity::ai::test_support::server(&folder).await?;
    let overworld = second.get_world_from_dimension(&Dimension::OVERWORLD);
    let extra = second.create_world("extra".to_string(), Dimension::OVERWORLD);
    let mut seen = saved(&overworld, &[A, B]).await;
    seen.extend(saved(&extra, &[C]).await);
    assert_once(&seen, &ours, "after the reload");
    close_levels(&second).await;
    Ok(())
}

/// FINAL §5 S12 / §3.12 step 2: a region still inside its tick after both joins (a hook that
/// sleeps, as a stuck plugin chain would) is reported and left out of the final save: its chunk
/// keeps the records of the last save, while the other region's new entity is saved.
#[tokio::test(flavor = "multi_thread")]
async fn a_region_hung_at_stop_is_left_out_of_the_final_save() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let _state = ShutdownStateGuard;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A, B]).await;
    let old_a = crystals(&world, A, 3);
    let old_b = crystals(&world, B, 3);
    let regions = world.enable_regions(RegionizerConfig::default())?;
    let a = regions.region_of_chunk(A).ok_or("a")?;
    let b = regions.region_of_chunk(B).ok_or("b")?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(config(Duration::from_millis(300))));

    server.save_all().await?;
    let new_a = crystals(&world, A, 1);
    let new_b = crystals(&world, B, 1);
    // S12 fix: it left A after A's last save; A is left out, B saved: it must load once.
    let moved = old_a[0];
    move_to(&server, &world, moved, B).await?;

    let entered = Arc::new(AtomicBool::new(false));
    let hook: TickHook = {
        let (entered, a_id) = (entered.clone(), a.id);
        Arc::new(move |_: &Arc<World>, region: &Arc<Region>, before: bool| {
            if before
                && region.id == a_id
                && region.region_tick.load(Ordering::Acquire) >= 5
                && !entered.swap(true, Ordering::AcqRel)
            {
                std::thread::sleep(Duration::from_millis(2500));
            }
        })
    };
    regions.set_tick_hook(Some(hook));
    let ticker = start_ticker(&server);
    let start = Instant::now();
    while !entered.load(Ordering::Acquire) {
        if start.elapsed() > Duration::from_secs(20) {
            return Err("region A never ticked free".into());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    crate::shutdown_server(&server, Some(ticker), &TaskTracker::new()).await;
    let steps = crate::shutdown_steps(&server);
    assert!(steps.contains(&"regions excluded"), "{steps:?}");
    assert!(steps.contains(&"worlds saved"), "{steps:?}");
    assert!(super::is_excluded(a.id));
    assert!(!super::is_excluded(b.id));
    // S12 fix: the chunk system never writes A's block data again.
    assert!(
        world.level.is_chunk_save_excluded(&A),
        "A's block data is excluded"
    );
    assert!(
        !world.level.is_chunk_save_excluded(&B),
        "B's block data is saved"
    );

    // Let the hung tick end before the statics are cleared and the folder is read again.
    tokio::time::sleep(Duration::from_millis(2600)).await;
    regions.set_tick_hook(None);
    drop(world);

    let second = crate::entity::ai::test_support::server(&folder).await?;
    let world = second.get_world_from_dimension(&Dimension::OVERWORLD);
    let in_a = saved(&world, &[A]).await;
    assert_once(&in_a, &old_a[1..], "A keeps its last save");
    assert!(!in_a.contains(&new_a[0]), "A was saved while it ran");
    assert!(
        !in_a.contains(&moved),
        "A kept the record of an entity that left it"
    );
    let in_b = saved(&world, &[B]).await;
    assert_once(&in_b, &old_b, "B");
    assert_once(&in_b, &new_b, "B's new entity");
    assert_once(&in_b, &[moved], "the entity that left A");
    close_levels(&second).await;
    Ok(())
}

/// FINAL §5 S12: players join and quit again and again in two free regions. Each join puts the
/// player into the region that owns its chunk, each quit runs inside that region and saves the
/// player, so the items it carries are neither lost nor doubled and no player is left behind.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_and_quit_storm_across_regions_keeps_every_item() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A, B]).await;
    let regions = world.enable_regions(RegionizerConfig::default())?;
    let a = regions.region_of_chunk(A).ok_or("a")?;
    let b = regions.region_of_chunk(B).ok_or("b")?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(config(Duration::from_secs(10))));
    let ticker = start_ticker(&server);
    wait_free(&server, 5).await?;

    let players: Vec<(String, Vector3<f64>, u64)> = (0..6)
        .map(|i| {
            let (chunk, region) = if i % 2 == 0 { (A, a.id) } else { (B, b.id) };
            (format!("Storm{i}"), spot(chunk, f64::from(i)), region)
        })
        .collect();
    let join = |name: String, position: Vector3<f64>| {
        let (server, world) = (server.clone(), world.clone());
        async move {
            server
                .spawn_simulated_player_with_persistence(
                    &world,
                    &name,
                    position,
                    GameMode::Spectator,
                    true,
                )
                .await
        }
    };
    let first = futures::future::join_all(
        players
            .iter()
            .map(|(name, position, _)| join(name.clone(), *position)),
    )
    .await;
    for player in first {
        let player = player?;
        player.set_held_item(Hand::Right, ItemStack::new(10, &Item::DIAMOND))?;
        player.disconnect().await?;
    }

    for round in 0..6 {
        let joined = futures::future::join_all(
            players
                .iter()
                .map(|(name, position, _)| join(name.clone(), *position)),
        )
        .await;
        let mut online = Vec::new();
        for (player, (name, _, region)) in joined.into_iter().zip(&players) {
            let player = player?;
            assert_eq!(
                player.inventory_count(&Item::DIAMOND),
                10,
                "round {round}: {name}'s diamonds"
            );
            let entity = world
                .get_player_by_id(player.entity_id())
                .ok_or("in the world")?;
            let chunk = entity.living_entity.entity.chunk_pos.load();
            assert_eq!(
                regions.owner_id(chunk),
                Some(*region),
                "round {round}: {name} joins into the region of its chunk"
            );
            online.push(player);
        }
        assert_eq!(world.players.load().len(), players.len());
        // Let the regions tick them a little, then all quit at once.
        tokio::time::sleep(Duration::from_millis(60)).await;
        let quits =
            futures::future::join_all(online.iter().map(|player| player.disconnect())).await;
        for quit in quits {
            quit?;
        }
        assert!(
            world.players.load().is_empty(),
            "round {round}: a player left behind"
        );
        assert!(server.get_all_players().is_empty(), "round {round}");
    }

    crate::shutdown_server(&server, Some(ticker), &TaskTracker::new()).await;
    Ok(())
}

/// A world with regions is unloaded while its region ticks free: its entities are saved through
/// the cut, and the loops forget its regions.
#[tokio::test(flavor = "multi_thread")]
async fn unloading_a_world_with_regions_saves_it_and_forgets_its_regions() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let overworld = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let extra = server.create_world("extra".to_string(), Dimension::OVERWORLD);
    prepare(&overworld, &[A, B]).await;
    prepare(&extra, &[C]).await;
    let ours = crystals(&extra, C, 4);
    overworld.enable_regions(RegionizerConfig::default())?;
    let regions = extra.enable_regions(RegionizerConfig::default())?;
    let c = regions.region_of_chunk(C).ok_or("c")?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(config(Duration::from_secs(10))));
    let ticker = start_ticker(&server);
    wait_free(&server, 5).await?;
    let loops = server.region_loops().ok_or("loops")?.clone();
    assert!(loops.deadline(c.id).is_some(), "the loops know the region");

    server.unload_world("extra").await?;
    assert!(
        !server
            .worlds
            .load()
            .iter()
            .any(|world| Arc::ptr_eq(world, &extra))
    );
    // A G tick later the loops still do not know it.
    let until = server.tick_count.load(Ordering::Relaxed) + 3;
    while server.tick_count.load(Ordering::Relaxed) < until {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        loops.deadline(c.id).is_none(),
        "the loops forgot the region"
    );
    crate::shutdown_server(&server, Some(ticker), &TaskTracker::new()).await;

    let second = crate::entity::ai::test_support::server(&folder).await?;
    let extra = second.create_world("extra".to_string(), Dimension::OVERWORLD);
    let seen = saved(&extra, &[C]).await;
    assert_once(&seen, &ours, "the unloaded world");
    close_levels(&second).await;
    Ok(())
}

/// The cut serializes entities exactly as the `global` save does: the same entities saved by a
/// `global` server and by a region server through the cut give equal chunk records.
#[tokio::test(flavor = "multi_thread")]
async fn the_cut_writes_the_records_global_writes() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let records_of = |server: &Arc<Server>| -> Vec<NbtCompound> {
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        let chunk = world.level.get_entity_chunk_sync(&A).expect("live chunk");
        let data = chunk.data.lock().unwrap_or_else(PoisonError::into_inner);
        data.clone()
    };
    let mut saved_by = Vec::new();
    let template = {
        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        prepare(&world, &[A]).await;
        crystals(&world, A, 3);
        server.save_all().await?;
        let records = records_of(&server);
        close_levels(&server).await;
        records
    };
    for regions in [false, true] {
        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        {
            world
                .level
                .loaded_chunks
                .insert(A, pumpkin_world::chunk::ChunkData::empty_sync(A.x, A.y));
            world
                .forced_chunks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(A);
            world.level.mark_chunks_as_newly_watched(&[A]);
            let chunk = world.level.get_entity_chunk(A).await;
            chunk
                .data
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone_from(&template);
            let _ = world.activate_entity_chunk(&chunk);
        }
        if regions {
            world.enable_regions(RegionizerConfig::default())?;
            assert!(server.plugin_manager.install_core_roots(roots()));
            assert!(server.saves_take_cut());
        } else {
            assert!(!server.saves_take_cut());
        }
        server.save_all().await?;
        saved_by.push(records_of(&server));
        close_levels(&server).await;
    }
    assert_eq!(saved_by[0].len(), 3);
    assert_eq!(
        saved_by[0], saved_by[1],
        "global and the cut save the same records"
    );
    Ok(())
}

/// S10 deferred round trip: block entity stamps are saved as world-clock values from a lagging
/// region and come back onto its clock when the chunk is read again: command block
/// `LastExecution`, vault `state_updating_resumes_at`, trial spawner `cooldown_ends_at` and
/// `next_mob_spawns_at`. In the region without lag the values stay as they are.
#[tokio::test(flavor = "multi_thread")]
async fn block_entity_stamps_round_trip_through_a_lagging_region() -> TestResult {
    const LAG: i64 = 2000;
    const STAMP: i64 = 5000;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A, B]).await;
    let regions = world.enable_regions(RegionizerConfig::default())?;
    let a = regions.region_of_chunk(A).ok_or("a")?;
    world
        .level_time
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .world_age = 3 * LAG;
    a.test_lag.store(LAG, Ordering::Relaxed);
    regions.sync_lockstep_clocks(world.world_clock_age());
    assert_eq!(a.lag(), LAG);

    let with_position = |mut nbt: NbtCompound, pos: BlockPos| {
        nbt.put_int("x", pos.0.x);
        nbt.put_int("y", pos.0.y);
        nbt.put_int("z", pos.0.z);
        nbt
    };
    let command_block = || {
        let mut nbt = NbtCompound::new();
        nbt.put_string("id", "minecraft:command_block".to_string());
        nbt.put_bool("UpdateLastExecution", true);
        nbt.put_long("LastExecution", STAMP);
        nbt
    };
    let vault = || {
        let mut data = NbtCompound::new();
        data.put_long("state_updating_resumes_at", STAMP);
        let mut nbt = NbtCompound::new();
        nbt.put_string("id", "minecraft:vault".to_string());
        nbt.put_compound("server_data", data);
        nbt
    };
    let spawner = || {
        let mut nbt = NbtCompound::new();
        nbt.put_string("id", "minecraft:trial_spawner".to_string());
        nbt.put_long("cooldown_ends_at", STAMP);
        nbt.put_long("next_mob_spawns_at", STAMP + 100);
        nbt
    };
    let stamps = |nbt: &NbtCompound| -> Vec<i64> {
        let mut out = Vec::new();
        for key in ["LastExecution", "cooldown_ends_at", "next_mob_spawns_at"] {
            if let Some(value) = nbt.get_long(key) {
                out.push(value);
            }
        }
        if let Some(value) = nbt
            .get_compound("server_data")
            .and_then(|data| data.get_long("state_updating_resumes_at"))
        {
            out.push(value);
        }
        out
    };
    for (chunk, lag) in [(A, LAG), (B, 0)] {
        for (i, make) in [&command_block as &dyn Fn() -> NbtCompound, &vault, &spawner]
            .into_iter()
            .enumerate()
        {
            let pos = BlockPos::new(chunk.x * 16 + i32::try_from(i)?, 64, chunk.y * 16);
            let nbt = with_position(make(), pos);
            let expected = stamps(&nbt);
            world
                .level
                .loaded_chunks
                .get(&chunk)
                .ok_or("chunk")?
                .pending_block_entities
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(pos, nbt);
            let entity = world.get_block_entity(&pos).ok_or("loaded")?;
            let mut live = NbtCompound::new();
            entity.write_internal(&mut live);
            let on_region_clock: Vec<i64> = expected.iter().map(|stamp| stamp - lag).collect();
            assert_eq!(
                stamps(&live),
                on_region_clock,
                "{chunk:?} #{i}: on the region's clock"
            );
            let saved = world.saved_block_entity_nbt(entity.as_ref());
            assert_eq!(
                stamps(&saved),
                expected,
                "{chunk:?} #{i}: saved as world-clock values"
            );
        }
    }
    close_levels(&server).await;
    Ok(())
}

/// S10 deferred item: a block entity read while its chunk had no owner yet (loaded without a
/// ticket, before the router fed it to the regionizer) keeps world-clock stamps; when the router
/// gives the chunk to a lagging region, they move onto that region's clock, and the save writes
/// the same world-clock values again.
#[tokio::test(flavor = "multi_thread")]
async fn a_block_entity_read_before_its_chunk_had_an_owner_moves_onto_the_owners_clock()
-> TestResult {
    const LAG: i64 = 2000;
    const STAMP: i64 = 5000;
    const D: Vector2<i32> = Vector2::new(8, 0);
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A, B]).await;
    let regions = world.enable_regions(RegionizerConfig::default())?;
    let a = regions.region_of_chunk(A).ok_or("a")?;
    world
        .level_time
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .world_age = 3 * LAG;
    a.test_lag.store(LAG, Ordering::Relaxed);
    regions.sync_lockstep_clocks(world.world_clock_age());
    assert_eq!(a.lag(), LAG);

    world
        .level
        .loaded_chunks
        .insert(D, pumpkin_world::chunk::ChunkData::empty_sync(D.x, D.y));
    assert_eq!(regions.owner_id(D), None, "D has no owner yet");
    let pos = BlockPos::new(D.x * 16, 64, D.y * 16);
    let mut nbt = NbtCompound::new();
    nbt.put_string("id", "minecraft:command_block".to_string());
    nbt.put_bool("UpdateLastExecution", true);
    nbt.put_long("LastExecution", STAMP);
    nbt.put_int("x", pos.0.x);
    nbt.put_int("y", pos.0.y);
    nbt.put_int("z", pos.0.z);
    world
        .level
        .loaded_chunks
        .get(&D)
        .ok_or("chunk")?
        .pending_block_entities
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(pos, nbt);
    let last_execution = |world: &World| -> Result<Option<i64>, String> {
        let entity = world.get_block_entity(&pos).ok_or("loaded")?;
        let mut live = NbtCompound::new();
        entity.write_internal(&mut live);
        Ok(live.get_long("LastExecution"))
    };
    assert_eq!(
        last_execution(&world)?,
        Some(STAMP),
        "on the world clock while unowned"
    );

    regions.route_loaded_changes(
        std::iter::once(pumpkin_world::level::LoadedChunkChange::Loaded(D)),
        0,
    );
    assert_eq!(
        regions.owner_id(D),
        Some(a.id),
        "D joined the lagging region"
    );
    assert_eq!(
        last_execution(&world)?,
        Some(STAMP - LAG),
        "on the owner's clock after the routing"
    );
    let entity = world.get_block_entity(&pos).ok_or("loaded")?;
    let saved = world.saved_block_entity_nbt(entity.as_ref());
    assert_eq!(
        saved.get_long("LastExecution"),
        Some(STAMP),
        "saved as world time"
    );
    close_levels(&server).await;
    Ok(())
}

/// FINAL §3.11 "chunk unload of entities" (S12): with free regions, the entities of an unloaded
/// chunk are taken out inside its owner (a core root that borrowed it), written to the chunk's
/// records exactly once, and come back exactly once when the chunk is read again; meanwhile a
/// spam of teleports moves entities in and out of the chunk.
#[tokio::test(flavor = "multi_thread")]
async fn chunk_unloads_inside_free_regions_keep_each_entity_once() -> TestResult {
    const E: Vector2<i32> = Vector2::new(2, 0);
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A, B]).await;
    // E: loaded and live, but neither forced nor watched, so it can be unloaded. It lies in A's
    // section, so A owns it.
    world
        .level
        .loaded_chunks
        .insert(E, pumpkin_world::chunk::ChunkData::empty_sync(E.x, E.y));
    let chunk = world.level.get_entity_chunk(E).await;
    let _ = world.activate_entity_chunk(&chunk);
    let mut ours = crystals(&world, A, 6);
    ours.extend(crystals(&world, B, 6));
    ours.extend(crystals(&world, E, 6));
    let regions = world.enable_regions(RegionizerConfig::default())?;
    assert_eq!(regions.owner_id(E), regions.owner_id(A), "A owns E");
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(config(Duration::from_secs(10))));
    assert!(
        world.region_quit_server().is_some(),
        "unloads run inside the owner"
    );
    let ticker = start_ticker(&server);
    wait_free(&server, 5).await?;

    let spots = vec![(world.clone(), A), (world.clone(), B), (world.clone(), E)];
    let stop = Arc::new(AtomicBool::new(false));
    let churn = {
        let (server, stop) = (server.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut seed = 0x2545_F491_4F6C_DD1Du64;
            while !stop.load(Ordering::Acquire) {
                churn_once(&server, &spots, &mut seed);
                std::thread::sleep(Duration::from_millis(1));
            }
        })
    };

    let live = |world: &World| -> Vec<Uuid> {
        world
            .entities
            .load()
            .iter()
            .map(|entity| entity.get_entity())
            .filter(|base| !base.is_removed())
            .map(|base| base.entity_uuid)
            .collect()
    };
    let mut unloaded_rounds = 0;
    for round in 0..10 {
        world.remove_entities_in_chunks([E]).await;
        let in_list = live(&world);
        let in_e = records(&world, &[E]);
        // (The spam may move an entity into E right after the unload, so only the counts are
        // checked: each entity live or in E's records, never both.)
        if !in_e.is_empty() {
            unloaded_rounds += 1;
        }
        let mut seen = in_list.clone();
        seen.extend(&in_e);
        assert_once(&seen, &ours, &format!("round {round}, unloaded"));
        // Read E again: its records come back once.
        let chunk = world.level.get_entity_chunk(E).await;
        let _ = world.activate_entity_chunk(&chunk);
        assert_once(&live(&world), &ours, &format!("round {round}, reloaded"));
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        unloaded_rounds > 0,
        "E's entities were never unloaded into its records"
    );

    stop.store(true, Ordering::Release);
    churn.join().map_err(|_| "the spam thread panicked")?;
    crate::shutdown_server(&server, Some(ticker), &TaskTracker::new()).await;
    Ok(())
}

/// FINAL §3.12 step 4: when a stuck chain holds the main token, the final cut waits only
/// `shutdown_join_timeout_ms` for it, then takes the regions without the main token. A region
/// the stuck chain borrowed is left out of that save (its chunks keep their last save); the
/// others are saved; the taken regions are given back afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn the_final_cut_leaves_out_a_region_a_stuck_chain_holds() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A, B]).await;
    world.enable_regions(RegionizerConfig::default())?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    // Idle loops (no ticker): only their join timeout, the cut's wait for the main token.
    assert!(server.set_region_loops(config(Duration::from_millis(300))));
    assert!(server.saves_take_cut());

    let held = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let chain = {
        let (server, world, held, release) =
            (server.clone(), world.clone(), held.clone(), release.clone());
        std::thread::spawn(move || {
            server.plugin_manager.run_as_core_root(&server, || {
                let _ = crate::server::regions::access::ensure(
                    crate::server::regions::access::Target::Chunk(world, A),
                    crate::server::regions::access::Access::Write,
                );
                held.store(true, Ordering::Release);
                let start = Instant::now();
                while !release.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(10)
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
        })
    };
    let start = Instant::now();
    while !held.load(Ordering::Acquire) {
        if start.elapsed() > Duration::from_secs(10) {
            return Err("the chain never borrowed A".into());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let start = Instant::now();
    let cut_server = server.clone();
    let cut_world = world.clone();
    let (skips_a, skips_b) = tokio::task::spawn_blocking(move || {
        cut_server.with_final_cut(std::slice::from_ref(&cut_world), |cut| {
            (
                cut.skips_chunk(&cut_world, A),
                cut.skips_chunk(&cut_world, B),
            )
        })
    })
    .await?;
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "the cut waited for the stuck chain"
    );
    assert!(skips_a, "A is lent to the stuck chain and left out");
    assert!(!skips_b, "B is taken and saved");
    assert!(held.load(Ordering::Acquire) && !release.load(Ordering::Acquire));

    release.store(true, Ordering::Release);
    chain.join().map_err(|_| "the chain thread panicked")?;
    // B was given back: a new chain borrows it at once.
    server.plugin_manager.run_as_core_root(&server, || {
        let _ = crate::server::regions::access::ensure(
            crate::server::regions::access::Target::Chunk(world.clone(), B),
            crate::server::regions::access::Access::Write,
        );
    });
    close_levels(&server).await;
    Ok(())
}

/// FINAL §5 S12 "stop with a plugin chain stuck": the whole stop (`shutdown_server`) with a
/// chain that holds the main token and region B. A player online in A quits at the kick without
/// waiting for the chain (S12 fix), B is left out and reported, A and the player are saved, and
/// the stop ends long before the chain does.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_does_not_wait_for_a_stuck_chain() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let _state = ShutdownStateGuard;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A, B]).await;
    let regions = world.enable_regions(RegionizerConfig::default())?;
    let a = regions.region_of_chunk(A).ok_or("a")?;
    let b = regions.region_of_chunk(B).ok_or("b")?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    // Idle loops (no ticker): their join timeout is every wait of the stop.
    assert!(server.set_region_loops(config(Duration::from_millis(300))));

    let player = server
        .spawn_simulated_player_with_persistence(
            &world,
            "Stopper",
            spot(A, 1.0),
            GameMode::Spectator,
            true,
        )
        .await?;
    player.set_held_item(Hand::Right, ItemStack::new(10, &Item::DIAMOND))?;
    server.save_all().await?;
    let new_a = crystals(&world, A, 1);
    let new_b = crystals(&world, B, 1);

    let (held, release) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let chain = stuck_chain(&server, &world, B, &held, &release);
    wait_for(&held, "the chain borrows B").await?;

    let start = Instant::now();
    crate::shutdown_server(&server, None, &TaskTracker::new()).await;
    let took = start.elapsed();
    let still_held = !release.load(Ordering::Acquire) && !chain.is_finished();
    release.store(true, Ordering::Release);
    chain.join().map_err(|_| "the chain thread panicked")?;
    assert!(still_held, "the chain ended before the stop did");
    assert!(
        took < Duration::from_secs(6),
        "the stop waited for the chain: {took:?}"
    );
    let steps = crate::shutdown_steps(&server);
    assert!(steps.contains(&"worlds saved"), "{steps:?}");
    assert!(super::is_excluded(b.id), "B is left out");
    assert!(!super::is_excluded(a.id), "A is saved");
    assert!(world.players.load().is_empty(), "the player left the world");
    drop(world);

    let second = crate::entity::ai::test_support::server(&folder).await?;
    let world = second.get_world_from_dimension(&Dimension::OVERWORLD);
    assert_once(&saved(&world, &[A]).await, &new_a, "A's new entity");
    assert!(
        !saved(&world, &[B]).await.contains(&new_b[0]),
        "B was saved"
    );
    let back = second
        .spawn_simulated_player_with_persistence(
            &world,
            "Stopper",
            spot(A, 1.0),
            GameMode::Spectator,
            true,
        )
        .await?;
    assert_eq!(
        back.inventory_count(&Item::DIAMOND),
        10,
        "the player's diamonds"
    );
    back.disconnect().await?;
    close_levels(&second).await;
    Ok(())
}

/// A plugin chain that borrowed the region of a world unloads that world while the region's
/// tick waits for the chain (S12 fix): the unload does not wait for that tick (it would wait
/// for the chain), the world's entities are saved once and retired, so the tick that resumes
/// after the chain runs none of them.
#[tokio::test(flavor = "multi_thread")]
async fn unloading_a_world_from_a_chain_that_holds_its_region_does_not_wait() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let overworld = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let extra = server.create_world("extra".to_string(), Dimension::OVERWORLD);
    prepare(&overworld, &[A]).await;
    prepare(&extra, &[C]).await;
    let ours = crystals(&extra, C, 4);
    overworld.enable_regions(RegionizerConfig::default())?;
    let regions = extra.enable_regions(RegionizerConfig::default())?;
    let c = regions.region_of_chunk(C).ok_or("c")?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(config(Duration::from_secs(5))));
    let ticker = start_ticker(&server);
    wait_free(&server, 3).await?;

    // C's next tick sleeps at its start; the chain borrows C meanwhile, so the tick waits for
    // the chain at its first element.
    let (armed, entered) = (
        Arc::new(AtomicBool::new(true)),
        Arc::new(AtomicBool::new(false)),
    );
    let hook: TickHook = {
        let (armed, entered, c_id) = (armed.clone(), entered.clone(), c.id);
        Arc::new(move |_: &Arc<World>, region: &Arc<Region>, before: bool| {
            if before && region.id == c_id && armed.swap(false, Ordering::AcqRel) {
                entered.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(300));
            }
        })
    };
    regions.set_tick_hook(Some(hook));
    wait_for(&entered, "C's tick starts").await?;

    let unload_server = server.clone();
    let (took, result) = server
        .plugin_manager
        .run_as_core_root_async(async {
            let _ = crate::server::regions::access::ensure(
                crate::server::regions::access::Target::Chunk(extra.clone(), C),
                crate::server::regions::access::Access::Write,
            );
            tokio::time::sleep(Duration::from_millis(400)).await;
            let start = Instant::now();
            let result = unload_server.unload_world("extra").await;
            (start.elapsed(), result)
        })
        .await;
    result?;
    assert!(
        took < Duration::from_secs(3),
        "the unload waited for the lent tick: {took:?}"
    );
    assert!(extra.is_retired());
    assert!(
        extra
            .entities
            .load()
            .iter()
            .all(|entity| entity.get_entity().is_removed()),
        "the unloaded world's entities are retired"
    );
    regions.set_tick_hook(None);
    crate::shutdown_server(&server, Some(ticker), &TaskTracker::new()).await;

    let second = crate::entity::ai::test_support::server(&folder).await?;
    let extra = second.create_world("extra".to_string(), Dimension::OVERWORLD);
    assert_once(&saved(&extra, &[C]).await, &ours, "the unloaded world");
    close_levels(&second).await;
    Ok(())
}

/// FINAL §5 S12 (S12 fix): a world is unloaded while a thread moves crystals between it and
/// another world (looked up by name, as portals do). Every crystal is saved exactly once over
/// both worlds after the stop: none saved in the unloaded world and in its new home, none
/// moved into the unloaded world after its save.
#[tokio::test(flavor = "multi_thread")]
async fn unloading_a_world_during_cross_world_churn_saves_each_entity_once() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let overworld = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let extra = server.create_world("extra".to_string(), Dimension::OVERWORLD);
    prepare(&overworld, &[A, B]).await;
    prepare(&extra, &[C]).await;
    let mut ours = crystals(&overworld, A, 8);
    ours.extend(crystals(&extra, C, 16));
    overworld.enable_regions(RegionizerConfig::default())?;
    extra.enable_regions(RegionizerConfig::default())?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(config(Duration::from_secs(10))));
    let ticker = start_ticker(&server);
    wait_free(&server, 3).await?;

    let names = [
        (overworld.get_world_name().to_string(), A),
        (overworld.get_world_name().to_string(), B),
        (extra.get_world_name().to_string(), C),
    ];
    let stop = Arc::new(AtomicBool::new(false));
    let churned = Arc::new(AtomicU64::new(0));
    let churn = {
        let (server, stop, churned) = (server.clone(), stop.clone(), churned.clone());
        std::thread::spawn(move || {
            let mut seed = 0x2545_F491_4F6C_DD1Du64;
            while !stop.load(Ordering::Acquire) {
                // The worlds as they are listed now: an unloaded one is no destination.
                let worlds = server.worlds.load();
                let spots: Vec<_> = names
                    .iter()
                    .filter_map(|(name, chunk)| {
                        worlds
                            .iter()
                            .find(|world| world.get_world_name() == name)
                            .map(|world| (world.clone(), *chunk))
                    })
                    .collect();
                churn_once(&server, &spots, &mut seed);
                churned.fetch_add(1, Ordering::Relaxed);
            }
        })
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    server.unload_world("extra").await?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    stop.store(true, Ordering::Release);
    churn.join().map_err(|_| "the spam thread panicked")?;
    assert!(churned.load(Ordering::Relaxed) > 0, "the spam ran");
    crate::shutdown_server(&server, Some(ticker), &TaskTracker::new()).await;

    let second = crate::entity::ai::test_support::server(&folder).await?;
    let overworld = second.get_world_from_dimension(&Dimension::OVERWORLD);
    let extra = second.create_world("extra".to_string(), Dimension::OVERWORLD);
    let mut seen = saved(&overworld, &[A, B]).await;
    seen.extend(saved(&extra, &[C]).await);
    assert_once(&seen, &ours, "after the unload and the stop");
    close_levels(&second).await;
    Ok(())
}

// ------------------------------------------------------------------------------------------------
// S12 deferred tests (s12t): quit + rejoin spam with pickups, stop with a stuck chain and a plugin.

/// The UUID of the persistent simulated player `name`
/// ([`Server::spawn_simulated_player_with_persistence`]).
fn simulated_uuid(name: &str) -> Uuid {
    Uuid::new_v3(
        &Uuid::NAMESPACE_OID,
        format!("pumpkin:simulated_player:{}", name.to_ascii_lowercase()).as_bytes(),
    )
}

/// Diamonds in the stacks (`id` + `count` compounds) of `compound` and everything inside it.
fn diamonds_in_compound(compound: &NbtCompound) -> u64 {
    let own = match compound.child_tags.get("id") {
        Some(NbtTag::String(id)) if &**id == "minecraft:diamond" => {
            match compound.child_tags.get("count") {
                Some(NbtTag::Byte(count)) => u64::try_from(*count).unwrap_or(0),
                Some(NbtTag::Short(count)) => u64::try_from(*count).unwrap_or(0),
                Some(NbtTag::Int(count)) => u64::try_from(*count).unwrap_or(0),
                _ => 1,
            }
        }
        _ => 0,
    };
    own + compound.child_tags.values().map(diamonds_in).sum::<u64>()
}

fn diamonds_in(tag: &NbtTag) -> u64 {
    match tag {
        NbtTag::Compound(compound) => diamonds_in_compound(compound),
        NbtTag::List(list) => list.iter().map(diamonds_in).sum(),
        _ => 0,
    }
}

/// Diamonds in the saved file of player `name` (inventory, ender chest, equipment).
fn diamonds_in_player_file(server: &Server, name: &str) -> Result<u64, String> {
    let data = server
        .player_data_storage
        .load_data(&simulated_uuid(name))
        .map_err(|error| error.to_string())?;
    Ok(data.map_or(0, |data| {
        ["Inventory", "EnderItems", "equipment"]
            .iter()
            .filter_map(|key| data.child_tags.get(*key))
            .map(diamonds_in)
            .sum()
    }))
}

/// Diamonds lying in `world` (live item entities), counted as a core root that borrowed the
/// regions of `chunks`, so that no pickup or merge runs meanwhile.
async fn ground_diamonds(
    server: &Arc<Server>,
    world: &Arc<World>,
    chunks: &[Vector2<i32>],
) -> Result<u64, Box<dyn std::error::Error>> {
    let (server, world, chunks) = (server.clone(), world.clone(), chunks.to_vec());
    Ok(tokio::task::spawn_blocking(move || {
        server.plugin_manager.run_as_core_root(&server, || {
            for chunk in chunks {
                let _ = crate::server::regions::access::ensure(
                    crate::server::regions::access::Target::Chunk(world.clone(), chunk),
                    crate::server::regions::access::Access::Write,
                );
            }
            world
                .entities
                .load()
                .iter()
                .filter(|entity| !entity.get_entity().is_removed())
                .filter_map(|entity| {
                    entity.get_item_entity().map(|item| {
                        let stack = item
                            .get_item_stack()
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        if stack.item.id == Item::DIAMOND.id {
                            u64::from(stack.item_count)
                        } else {
                            0
                        }
                    })
                })
                .sum::<u64>()
        })
    })
    .await?)
}

/// Diamonds in the saved entity records of `chunks` (a fresh server's first load).
async fn saved_ground_diamonds(world: &World, chunks: &[Vector2<i32>]) -> u64 {
    let mut diamonds = 0;
    for chunk in chunks {
        let chunk = world.level.get_entity_chunk(*chunk).await;
        let data = chunk.data.lock().unwrap_or_else(PoisonError::into_inner);
        diamonds += data.iter().map(diamonds_in_compound).sum::<u64>();
    }
    diamonds
}

/// `count` diamonds dropped at `at` (in `chunk`), no gravity, picked up after `delay` ticks; as
/// a core root that borrowed the region of `chunk` (the regions run free).
async fn drop_diamonds(
    server: &Arc<Server>,
    world: &Arc<World>,
    chunk: Vector2<i32>,
    at: Vector3<f64>,
    count: u8,
    delay: u8,
) -> TestResult {
    let (server, world) = (server.clone(), world.clone());
    let spawned = tokio::task::spawn_blocking(move || {
        server.plugin_manager.run_as_core_root(&server, || {
            let _ = crate::server::regions::access::ensure(
                crate::server::regions::access::Target::Chunk(world.clone(), chunk),
                crate::server::regions::access::Access::Write,
            );
            let entity = Entity::new(world.clone(), at, &EntityType::ITEM);
            entity.set_has_no_gravity(true);
            let item = ItemEntity::new_with_velocity(
                entity,
                ItemStack::new(count, &Item::DIAMOND),
                Vector3::new(0.0, 0.0, 0.0),
                delay,
            );
            world.spawn_entity(Arc::new(item))
        })
    })
    .await?;
    if spawned {
        Ok(())
    } else {
        Err("the diamonds were not spawned".into())
    }
}

/// Joins `name` (survival, persistent), retrying while its previous session is still online.
async fn join_retry(
    server: &Arc<Server>,
    world: &Arc<World>,
    name: &str,
    at: Vector3<f64>,
) -> Result<Arc<SimulatedPlayer>, String> {
    // A deadline, not a count: timer steps differ between systems, and a loaded machine
    // (the full suite) can make a quit slow.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match server
            .spawn_simulated_player_with_persistence(world, name, at, GameMode::Survival, true)
            .await
        {
            Ok(player) => return Ok(player),
            Err(error) if error.contains("already online") && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            Err(error) if error.contains("already online") => {
                return Err(format!("{name} never got back in"));
            }
            Err(error) => return Err(error),
        }
    }
}

/// One session of `name`: join, stay `pause`, quit. With `race` the player joins again while
/// its quit still runs (it gets in as soon as the old session is gone), then quits again.
async fn picker_session(
    server: Arc<Server>,
    world: Arc<World>,
    name: String,
    at: Vector3<f64>,
    pause: Duration,
    race: bool,
) -> Result<(), String> {
    let player = join_retry(&server, &world, &name, at).await?;
    tokio::time::sleep(pause).await;
    if race {
        // The quit and the new login are two tasks, as two connections are: a login that
        // waits for the main token blocking its thread must not hold up the quit.
        let quit = tokio::spawn(async move { player.disconnect().await });
        let again = {
            let (server, world, name) = (server.clone(), world.clone(), name.clone());
            tokio::spawn(async move { join_retry(&server, &world, &name, at).await })
        };
        let (quit, again) = (
            quit.await.map_err(|error| error.to_string())?,
            again.await.map_err(|error| error.to_string())?,
        );
        quit?;
        let again = again?;
        tokio::time::sleep(pause / 2).await;
        again.disconnect().await?;
    } else {
        player.disconnect().await?;
    }
    Ok(())
}

/// S12 deferred (FINAL §5 S12, quit + rejoin spam *with pickups*): six survival players in two
/// free regions join and quit again and again while diamonds lie at their feet with random
/// pickup delays, so items are picked up just before, during and after quits; half of the
/// players join again while their quit is still running, and `save-all` runs all the time.
/// After every round (everybody offline) the diamonds on the ground plus those in the player
/// files are exactly the diamonds dropped: none doubled, none lost. Then the server stops while
/// everybody is online and picking up, and a new server on the same folder has the same total.
#[tokio::test(flavor = "multi_thread")]
#[expect(clippy::too_many_lines, reason = "one scenario, step by step")]
async fn quit_and_rejoin_spam_while_picking_up_keeps_every_item() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A, B]).await;
    world.enable_regions(RegionizerConfig::default())?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(config(Duration::from_secs(10))));
    assert!(server.saves_take_cut());
    let ticker = start_ticker(&server);
    wait_free(&server, 5).await?;

    let players: Vec<(String, Vector3<f64>, Vector2<i32>)> = (0..6)
        .map(|i| {
            let chunk = if i % 2 == 0 { A } else { B };
            (format!("Picker{i}"), spot(chunk, f64::from(i)), chunk)
        })
        .collect();
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move |below: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % below
    };

    // `save-all` again and again during the whole spam.
    let stop_saving = Arc::new(AtomicBool::new(false));
    let saves = {
        let (server, stop) = (server.clone(), stop_saving.clone());
        tokio::spawn(async move {
            let mut done = 0u64;
            while !stop.load(Ordering::Acquire) {
                server.save_all().await?;
                done += 1;
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            Ok::<u64, String>(done)
        })
    };

    let mut dropped = 0u64;
    let mut carried = 0u64;
    let mut rounds_with_pickups = 0;
    for round in 0..10u64 {
        for (_, at, chunk) in &players {
            for _ in 0..3 {
                let count = 1 + next(5);
                drop_diamonds(
                    &server,
                    &world,
                    *chunk,
                    *at,
                    u8::try_from(count)?,
                    // 0-3 ticks: shorter than a session, so pickups fall before and during
                    // the quits.
                    u8::try_from(next(4))?,
                )
                .await?;
                dropped += count;
            }
        }
        let sessions = players.iter().enumerate().map(|(i, (name, at, _))| {
            let pause = Duration::from_millis(20 + next(100));
            let race = (round + i as u64).is_multiple_of(2);
            // One task per player, as one connection each.
            tokio::spawn(picker_session(
                server.clone(),
                world.clone(),
                name.clone(),
                *at,
                pause,
                race,
            ))
        });
        for session in futures::future::join_all(sessions).await {
            session.map_err(|error| error.to_string())??;
        }
        assert!(
            world.players.load().is_empty(),
            "round {round}: a player left behind"
        );
        let ground = ground_diamonds(&server, &world, &[A, B]).await?;
        let before = carried;
        carried = players
            .iter()
            .map(|(name, ..)| diamonds_in_player_file(&server, name))
            .sum::<Result<u64, String>>()?;
        if carried > before {
            rounds_with_pickups += 1;
        }
        assert_eq!(
            ground + carried,
            dropped,
            "round {round}: {ground} on the ground + {carried} carried != {dropped} dropped"
        );
    }
    // The pickups really happen in the sessions (the test is about them).
    assert!(
        carried * 4 >= dropped,
        "too few pickups: {carried} of {dropped} carried"
    );
    assert!(
        rounds_with_pickups >= 5,
        "pickups in only {rounds_with_pickups} of 10 rounds"
    );

    // The stop while everybody is online and picking up.
    for (_, at, chunk) in &players {
        drop_diamonds(&server, &world, *chunk, *at, 3, u8::try_from(next(10))?).await?;
        dropped += 3;
    }
    let mut online = Vec::new();
    for (name, at, _) in &players {
        online.push(join_retry(&server, &world, name, *at).await?);
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    stop_saving.store(true, Ordering::Release);
    let saved_times = saves.await??;
    assert!(saved_times > 0, "no save-all ran");
    crate::shutdown_server(&server, Some(ticker), &TaskTracker::new()).await;
    drop(online);
    drop(world);

    let second = crate::entity::ai::test_support::server(&folder).await?;
    let world = second.get_world_from_dimension(&Dimension::OVERWORLD);
    let ground = saved_ground_diamonds(&world, &[A, B]).await;
    let carried = players
        .iter()
        .map(|(name, ..)| diamonds_in_player_file(&second, name))
        .sum::<Result<u64, String>>()?;
    assert_eq!(
        ground + carried,
        dropped,
        "after the stop: {ground} on the ground + {carried} carried != {dropped} dropped"
    );
    close_levels(&second).await;
    Ok(())
}

/// What a [`DisablePlugin`] runs as its `on_unload`.
type UnloadHook = Box<dyn Fn() -> PluginFuture<'static, Result<(), String>> + Send + Sync>;

/// A plugin that runs its hook as its `on_unload` (Paper's `onDisable`).
struct DisablePlugin(UnloadHook);

impl Plugin for DisablePlugin {
    fn on_unload(&self, _context: Arc<Context>) -> PluginFuture<'_, Result<(), String>> {
        (self.0)()
    }
}

/// Loads the one plugin `<name>.s12t` from memory, once. The instance is made at the load: a
/// loader that kept it would look like a running call to the unload (its library drain).
struct DisableLoader {
    name: &'static str,
    hook: std::sync::Mutex<Option<UnloadHook>>,
}

impl DisableLoader {
    fn path(&self) -> std::path::PathBuf {
        std::path::PathBuf::from(format!("{}.s12t", self.name))
    }
}

impl PluginLoader for DisableLoader {
    fn load<'a>(&'a self, path: &'a std::path::Path) -> PluginLoadFuture<'a> {
        Box::pin(async move {
            let hook = self
                .hook
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            let (true, Some(hook)) = (path == self.path(), hook) else {
                return Err(LoaderError::InvalidLoaderData);
            };
            let metadata = PluginMetadata {
                name: self.name.to_string(),
                version: "1".to_string(),
                authors: Vec::new(),
                description: String::new(),
                dependencies: Vec::new(),
                permissions: Vec::new(),
            };
            Ok((
                Arc::new(DisablePlugin(hook)) as Arc<dyn Plugin>,
                metadata,
                Box::new(()) as Box<dyn std::any::Any + Send + Sync>,
            ))
        })
    }

    fn can_load(&self, path: &std::path::Path) -> bool {
        path == self.path()
    }

    fn unload(&self, _data: Box<dyn std::any::Any + Send + Sync>) -> PluginUnloadFuture<'_> {
        Box::pin(async { Ok(()) })
    }

    fn can_unload(&self) -> bool {
        true
    }
}

/// Loads a [`DisablePlugin`] running `unload` into `server`.
async fn load_disable_plugin(
    server: &Arc<Server>,
    name: &'static str,
    unload: UnloadHook,
) -> TestResult {
    let loader = Arc::new(DisableLoader {
        name,
        hook: std::sync::Mutex::new(Some(unload)),
    });
    let path = loader.path();
    let _ = server.plugin_manager.add_loader(server, loader).await;
    server
        .plugin_manager
        .try_load_plugin(server, &path)
        .await
        .map_err(|error| format!("loading {name}: {error}"))?;
    assert!(server.plugin_manager.is_plugin_active(name));
    Ok(())
}

/// What [`stop_setup`] made.
struct StopSetup {
    server: Arc<Server>,
    world: Arc<World>,
    player: Arc<SimulatedPlayer>,
    a: RegionId,
    b: RegionId,
}

/// The join timeout of the stop tests.
const STOP_JOIN: Duration = Duration::from_millis(300);

/// Sets `release` after `after` unless the returned guard was dropped before (a watchdog: a stop
/// that waits for a stuck chain fails its test instead of hanging it).
fn release_after(release: &Arc<AtomicBool>, after: Duration) -> impl Drop {
    struct Watchdog(Arc<AtomicBool>);
    impl Drop for Watchdog {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let (release, cancelled) = (release.clone(), Arc::new(AtomicBool::new(false)));
    let watched = cancelled.clone();
    std::thread::spawn(move || {
        let start = Instant::now();
        while start.elapsed() < after {
            if watched.load(Ordering::Acquire) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        release.store(true, Ordering::Release);
    });
    Watchdog(cancelled)
}

/// A server with two idle regions A and B (no ticker), loops joined within 300 ms, a simulated
/// player in A with 10 diamonds and a saved world.
async fn stop_setup(
    folder: &tempfile::TempDir,
    name: &str,
) -> Result<StopSetup, Box<dyn std::error::Error>> {
    let server = crate::entity::ai::test_support::server(folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A, B]).await;
    let regions = world.enable_regions(RegionizerConfig::default())?;
    let a = regions.region_of_chunk(A).ok_or("a")?;
    let b = regions.region_of_chunk(B).ok_or("b")?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(config(STOP_JOIN)));
    let player = server
        .spawn_simulated_player_with_persistence(
            &world,
            name,
            spot(A, 1.0),
            GameMode::Survival,
            true,
        )
        .await?;
    player.set_held_item(Hand::Right, ItemStack::new(10, &Item::DIAMOND))?;
    server.save_all().await?;
    Ok(StopSetup {
        server,
        world,
        player,
        a: a.id,
        b: b.id,
    })
}

/// S12 deferred (FINAL §5 S12 "stop with a plugin chain stuck", through a real plugin unload):
/// a plugin is loaded whose `on_unload` calls into the world (it gives the online player 5
/// emeralds as a core root, as a plugin's `onDisable` that touches a player does) while a chain
/// holds the main token and region B for 3 s.
///
/// CHARACTERIZATION TEST: it PINS the pre-existing wait (`impl_S12` "Deferred", stop with a
/// plugin chain stuck through a real `onDisable`) and must be rewritten when that wait gets a
/// bound; [`a_stop_ends_in_time_even_when_on_unload_needs_the_main_token`] (ignored) is the
/// test waiting for that fix. The stop unloads plugins before the final cut (Paper's order),
/// and an `on_unload` that needs the main token waits for it like Paper's `onDisable` waits for
/// a hung main thread. So the stop takes as long as the chain holds (3 s, far above the 300 ms
/// join timeout), not longer: then the plugin's change is made, the final cut takes every
/// region (the chain has ended, nothing is left out) and the stop ends.
#[tokio::test(flavor = "multi_thread")]
#[expect(clippy::too_many_lines, reason = "one scenario, step by step")]
async fn a_stop_waits_for_a_stuck_chain_only_through_an_on_unload_that_needs_the_main_token()
-> TestResult {
    const HOLD: Duration = Duration::from_secs(3);
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let _state = ShutdownStateGuard;
    let folder = tempfile::tempdir()?;
    let StopSetup {
        server,
        world,
        player,
        a,
        b,
    } = stop_setup(&folder, "Disabler").await?;
    let uuid = simulated_uuid("Disabler");

    let disabled_at: Arc<std::sync::Mutex<Option<Instant>>> = Arc::default();
    let loaded = {
        let (server, world, disabled_at) =
            (Arc::downgrade(&server), world.clone(), disabled_at.clone());
        load_disable_plugin(
            &server.upgrade().ok_or("server")?,
            "s12t_world_disable",
            Box::new(move || -> PluginFuture<'static, Result<(), String>> {
                let (server, world, disabled_at) =
                    (server.clone(), world.clone(), disabled_at.clone());
                Box::pin(async move {
                    let server = server.upgrade().ok_or("server gone")?;
                    tokio::task::spawn_blocking(move || {
                        server.plugin_manager.run_as_core_root(&server, || {
                            let player = world.get_player_by_uuid(uuid).ok_or("no player")?;
                            let _ = crate::server::regions::access::ensure(
                                crate::server::regions::access::Target::Entity(
                                    player.clone() as Arc<dyn EntityBase>
                                ),
                                crate::server::regions::access::Access::Write,
                            );
                            let mut emeralds = ItemStack::new(5, &Item::EMERALD);
                            if !player.inventory.insert_stack_anywhere(&mut emeralds) {
                                return Err("no room for the emeralds".to_string());
                            }
                            *disabled_at.lock().unwrap_or_else(PoisonError::into_inner) =
                                Some(Instant::now());
                            Ok(())
                        })
                    })
                    .await
                    .map_err(|error| error.to_string())?
                })
            }),
        )
        .await
    };
    loaded?;
    let new_a = crystals(&world, A, 1);
    let new_b = crystals(&world, B, 1);

    let (held, release) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let chain = stuck_chain(&server, &world, B, &held, &release);
    wait_for(&held, "the chain borrows B").await?;
    let released_at: Arc<std::sync::Mutex<Option<Instant>>> = Arc::default();
    let releaser = {
        let (release, released_at) = (release.clone(), released_at.clone());
        std::thread::spawn(move || {
            std::thread::sleep(HOLD);
            *released_at.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
            release.store(true, Ordering::Release);
        })
    };

    let start = Instant::now();
    crate::shutdown_server(&server, None, &TaskTracker::new()).await;
    let took = start.elapsed();
    releaser.join().map_err(|_| "the releaser panicked")?;
    chain.join().map_err(|_| "the chain thread panicked")?;
    let released_at = released_at
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .ok_or("never released")?;
    let disabled_at = disabled_at
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .ok_or("on_unload never changed the player")?;
    assert!(
        disabled_at >= released_at,
        "on_unload got the main token while the chain held it"
    );
    assert!(
        took >= HOLD.saturating_sub(Duration::from_millis(100)),
        "the stop did not wait for the on_unload: {took:?}"
    );
    assert!(
        took < HOLD + Duration::from_secs(4),
        "the stop waited longer than the chain held: {took:?}"
    );
    let steps = crate::shutdown_steps(&server);
    for step in ["plugins unloaded", "players saved", "worlds saved"] {
        assert!(steps.contains(&step), "{step}: {steps:?}");
    }
    assert!(!super::is_excluded(a), "A is saved");
    assert!(
        !super::is_excluded(b),
        "B is saved (the chain ended before the cut)"
    );
    assert!(world.players.load().is_empty(), "the player left the world");
    drop((player, world));

    let second = crate::entity::ai::test_support::server(&folder).await?;
    let world = second.get_world_from_dimension(&Dimension::OVERWORLD);
    assert_once(&saved(&world, &[A]).await, &new_a, "A's new entity");
    assert_once(&saved(&world, &[B]).await, &new_b, "B's new entity");
    let back = second
        .spawn_simulated_player_with_persistence(
            &world,
            "Disabler",
            spot(A, 1.0),
            GameMode::Survival,
            true,
        )
        .await?;
    assert_eq!(back.inventory_count(&Item::DIAMOND), 10, "the diamonds");
    assert_eq!(
        back.inventory_count(&Item::EMERALD),
        5,
        "the on_unload's emeralds"
    );
    back.disconnect().await?;
    close_levels(&second).await;
    Ok(())
}

/// S12 deferred, the other case: a plugin is loaded whose `on_unload` does not need the main
/// token (it only notes that it ran), while a chain holds the main token and region B for up to
/// 60 s (the deferred scenario; released explicitly once the stop returned, or by a watchdog
/// after 30 s so a regression fails instead of hanging). The stop unloads the plugin, the final
/// cut leaves B out and saves the rest, and the stop ends within the documented bound (FINAL
/// §3.12 / S12 fix: the joins and the final cut wait at most the join timeout each, here 300
/// ms; bound 3 x that + 5 s for the plugin drain and a loaded machine) while the chain still
/// holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_with_a_plugin_and_a_stuck_chain_ends_in_time_when_on_unload_needs_no_main_token()
-> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let _state = ShutdownStateGuard;
    let folder = tempfile::tempdir()?;
    let StopSetup {
        server,
        world,
        player,
        a,
        b,
    } = stop_setup(&folder, "Unloader").await?;
    let unloaded = Arc::new(AtomicBool::new(false));
    let loaded = {
        let unloaded = unloaded.clone();
        load_disable_plugin(
            &server,
            "s12t_plain_disable",
            Box::new(move || -> PluginFuture<'static, Result<(), String>> {
                let unloaded = unloaded.clone();
                Box::pin(async move {
                    unloaded.store(true, Ordering::Release);
                    Ok(())
                })
            }),
        )
        .await
    };
    loaded?;
    let new_a = crystals(&world, A, 1);
    let new_b = crystals(&world, B, 1);
    let (held, release) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let chain = stuck_chain_for(&server, &world, B, &held, &release, Duration::from_secs(60));
    wait_for(&held, "the chain borrows B").await?;
    let watchdog = release_after(&release, Duration::from_secs(30));

    let start = Instant::now();
    crate::shutdown_server(&server, None, &TaskTracker::new()).await;
    let took = start.elapsed();
    let still_held = !release.load(Ordering::Acquire) && !chain.is_finished();
    release.store(true, Ordering::Release);
    chain.join().map_err(|_| "the chain thread panicked")?;
    drop(watchdog);
    assert!(still_held, "the chain ended before the stop did: {took:?}");
    let bound = STOP_JOIN * 3 + Duration::from_secs(5);
    assert!(took < bound, "the stop waited for the chain: {took:?}");
    assert!(unloaded.load(Ordering::Acquire), "on_unload ran");
    assert!(!server.plugin_manager.is_plugin_loaded("s12t_plain_disable"));
    let steps = crate::shutdown_steps(&server);
    for step in ["plugins unloaded", "players saved", "worlds saved"] {
        assert!(steps.contains(&step), "{step}: {steps:?}");
    }
    assert!(super::is_excluded(b), "B is left out");
    assert!(!super::is_excluded(a), "A is saved");
    drop((player, world));

    let second = crate::entity::ai::test_support::server(&folder).await?;
    let world = second.get_world_from_dimension(&Dimension::OVERWORLD);
    assert_once(&saved(&world, &[A]).await, &new_a, "A's new entity");
    assert!(
        !saved(&world, &[B]).await.contains(&new_b[0]),
        "B was saved"
    );
    let back = second
        .spawn_simulated_player_with_persistence(
            &world,
            "Unloader",
            spot(A, 1.0),
            GameMode::Survival,
            true,
        )
        .await?;
    assert_eq!(back.inventory_count(&Item::DIAMOND), 10, "the diamonds");
    back.disconnect().await?;
    close_levels(&second).await;
    Ok(())
}

/// s12t fix (found by the hard-kill loop): in region mode an autosave cut serializes the online
/// players together with the entities, so a player file is never older or newer than the
/// entity files of the same save (a kill between the two used to lose what a player had picked
/// up since the last player snapshot). The separate player snapshot timer is off then.
#[tokio::test(flavor = "multi_thread")]
async fn an_autosave_cut_saves_the_players_with_the_entities() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A]).await;
    world.enable_regions(RegionizerConfig::default())?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(config(Duration::from_secs(10))));
    assert!(server.autosave_cut_saves_players());
    let player = server
        .spawn_simulated_player_with_persistence(
            &world,
            "Autosaver",
            spot(A, 1.0),
            GameMode::Survival,
            true,
        )
        .await?;
    player.set_held_item(Hand::Right, ItemStack::new(7, &Item::DIAMOND))?;
    assert_eq!(diamonds_in_player_file(&server, "Autosaver")?, 0);
    let ticket = server.request_autosave_cut();
    server.autosave_entities_cut(ticket).await;
    assert_eq!(
        diamonds_in_player_file(&server, "Autosaver")?,
        7,
        "the autosave cut wrote the player"
    );
    player.disconnect().await?;
    crate::shutdown_server(&server, None, &TaskTracker::new()).await;
    Ok(())
}

/// s12t review fix: two logins of one player at the same moment (neither sees the other
/// online yet) never both read the player's files and enter the world; the admission of a
/// UUID is one at a time ([`crate::data::player_server::ServerPlayerData::begin_join`]), and the
/// second finds the first online and is refused as a duplicate. A spawn of a name that is
/// online is refused too.
#[tokio::test(flavor = "multi_thread")]
async fn two_simultaneous_logins_of_one_player_let_only_one_in() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A]).await;
    for round in 0..20 {
        let logins = (0..2).map(|_| {
            let (server, world) = (server.clone(), world.clone());
            tokio::spawn(async move {
                server
                    .spawn_simulated_player_with_persistence(
                        &world,
                        "Twin",
                        spot(A, 1.0),
                        GameMode::Survival,
                        true,
                    )
                    .await
            })
        });
        let mut inside = Vec::new();
        for login in futures::future::join_all(logins).await {
            match login? {
                Ok(player) => inside.push(player),
                Err(error) => assert!(error.contains("already online"), "round {round}: {error}"),
            }
        }
        assert_eq!(inside.len(), 1, "round {round}: both logins got in");
        let in_world = world
            .players
            .load()
            .iter()
            .filter(|player| player.gameprofile.id == simulated_uuid("Twin"))
            .count();
        assert_eq!(in_world, 1, "round {round}: {in_world} copies in the world");
        let again = server
            .spawn_simulated_player_with_persistence(
                &world,
                "Twin",
                spot(A, 1.0),
                GameMode::Survival,
                true,
            )
            .await;
        assert!(
            again
                .as_ref()
                .is_err_and(|error| error.contains("already online")),
            "round {round}: a spawn of an online name was not refused"
        );
        for player in inside {
            player.disconnect().await?;
        }
    }
    close_levels(&server).await;
    Ok(())
}

/// s12t review fix: an autosave cut (as a quit asks for one) queued behind a chain that holds
/// the main token and never ends does not hold the stop up: the stop gives it up (it saves
/// everything itself) and ends within its bound while the chain still holds; the player in A is
/// saved by the stop.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_gives_up_an_autosave_cut_queued_behind_a_stuck_chain() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let _state = ShutdownStateGuard;
    let folder = tempfile::tempdir()?;
    let StopSetup {
        server,
        world,
        player,
        a,
        b,
    } = stop_setup(&folder, "Queued").await?;
    assert!(server.autosave_cut_saves_players());
    player.set_held_item(Hand::Right, ItemStack::new(12, &Item::DIAMOND))?;
    let (held, release) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let chain = stuck_chain_for(&server, &world, B, &held, &release, Duration::from_secs(60));
    wait_for(&held, "the chain borrows B").await?;
    let watchdog = release_after(&release, Duration::from_secs(30));
    let queued = {
        let server2 = server.clone();
        let ticket = server.request_autosave_cut();
        server.spawn_task(async move { server2.autosave_entities_cut(ticket).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!queued.is_finished(), "the cut did not wait for the chain");

    let start = Instant::now();
    crate::shutdown_server(&server, None, &TaskTracker::new()).await;
    let took = start.elapsed();
    let still_held = !release.load(Ordering::Acquire) && !chain.is_finished();
    release.store(true, Ordering::Release);
    chain.join().map_err(|_| "the chain thread panicked")?;
    drop(watchdog);
    assert!(still_held, "the chain ended before the stop did: {took:?}");
    let bound = STOP_JOIN * 3 + Duration::from_secs(5);
    assert!(took < bound, "the stop waited for the queued cut: {took:?}");
    assert!(queued.is_finished(), "the queued cut is still waiting");
    assert!(super::is_excluded(b), "B is left out");
    assert!(!super::is_excluded(a), "A is saved");
    drop((player, world));
    assert_eq!(
        diamonds_in_player_file(&server, "Queued")?,
        12,
        "the stop saved the player"
    );
    Ok(())
}

/// The test waiting for the deferred fix of
/// [`a_stop_waits_for_a_stuck_chain_only_through_an_on_unload_that_needs_the_main_token`]
/// (`impl_S12` "Deferred"): a stop whose plugin `on_unload` needs the main token while a chain
/// holds it 60 s should still end within the stop's bound. Ignored until that wait gets a bound.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "pre-existing: on_unload waits for the main token (impl_S12 Deferred)"]
async fn a_stop_ends_in_time_even_when_on_unload_needs_the_main_token() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let _state = ShutdownStateGuard;
    let folder = tempfile::tempdir()?;
    let StopSetup { server, world, .. } = stop_setup(&folder, "Bounded").await?;
    let weak = Arc::downgrade(&server);
    load_disable_plugin(
        &server,
        "s12t_bounded_disable",
        Box::new(move || -> PluginFuture<'static, Result<(), String>> {
            let weak = weak.clone();
            Box::pin(async move {
                let server = weak.upgrade().ok_or("server gone")?;
                tokio::task::spawn_blocking(move || {
                    server.plugin_manager.run_as_core_root(&server, || ());
                })
                .await
                .map_err(|error| error.to_string())
            })
        }),
    )
    .await?;
    let (held, release) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let chain = stuck_chain_for(&server, &world, B, &held, &release, Duration::from_secs(60));
    wait_for(&held, "the chain borrows B").await?;
    let watchdog = release_after(&release, Duration::from_secs(30));
    let start = Instant::now();
    crate::shutdown_server(&server, None, &TaskTracker::new()).await;
    let took = start.elapsed();
    release.store(true, Ordering::Release);
    chain.join().map_err(|_| "the chain thread panicked")?;
    drop(watchdog);
    let bound = STOP_JOIN * 3 + Duration::from_secs(5);
    assert!(took < bound, "the stop waited for the chain: {took:?}");
    Ok(())
}

/// Copies the folder `from` into `to` (a world folder of a running server, as a kill leaves it).
fn copy_folder(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_folder(&entry.path(), &target)?;
        } else if entry.file_name() != "session.lock" {
            // Not `fs::copy`: the server keeps its region files open for writing, and std's
            // `File::open` shares reading, writing and deleting.
            let mut source = std::fs::File::open(entry.path())?;
            std::io::copy(&mut source, &mut std::fs::File::create(target)?)?;
        }
    }
    Ok(())
}

/// s12t review fix (hard kill inside a cut's writes): an autosave cut commits its journal
/// before it writes, and a server started on the files as a kill right after that commit left
/// them writes the journal again: the player has what it picked up and the new entities are
/// there, as in the cut, and the journal is gone. The same files without the journal still
/// have the state of before (so the journal is what carried the cut).
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_killed_before_its_writes_is_written_again_from_its_journal() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A]).await;
    world.enable_regions(RegionizerConfig::default())?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(config(Duration::from_secs(10))));
    assert!(server.autosave_cut_saves_players());
    let player = server
        .spawn_simulated_player_with_persistence(
            &world,
            "Journaled",
            spot(A, 1.0),
            GameMode::Survival,
            true,
        )
        .await?;
    player.set_held_item(Hand::Right, ItemStack::new(9, &Item::DIAMOND))?;
    let old = crystals(&world, A, 2);
    server.save_all().await?;
    assert_eq!(diamonds_in_player_file(&server, "Journaled")?, 9);

    player.set_held_item(Hand::Right, ItemStack::new(13, &Item::DIAMOND))?;
    let new = crystals(&world, A, 2);
    server
        .save_cut_state
        .hooks
        .kill_after_journal
        .store(true, Ordering::Release);
    let ticket = server.request_autosave_cut();
    server.autosave_entities_cut(ticket).await;
    let root = folder.path();
    assert!(
        root.join(super::super::cut_journal::FILE_NAME).exists(),
        "no journal was committed"
    );
    assert_eq!(
        diamonds_in_player_file(&server, "Journaled")?,
        9,
        "the cut wrote although it was killed"
    );
    let killed = tempfile::tempdir()?;
    copy_folder(root, killed.path())?;
    let without = tempfile::tempdir()?;
    copy_folder(root, without.path())?;
    std::fs::remove_file(without.path().join(super::super::cut_journal::FILE_NAME))?;
    player.disconnect().await?;
    crate::shutdown_server(&server, None, &TaskTracker::new()).await;
    drop(world);

    let replayed = crate::entity::ai::test_support::server(&killed).await?;
    assert!(
        !killed
            .path()
            .join(super::super::cut_journal::FILE_NAME)
            .exists(),
        "the journal was not deleted after the replay"
    );
    assert_eq!(
        diamonds_in_player_file(&replayed, "Journaled")?,
        13,
        "the player of the journal"
    );
    let replayed_world = replayed.get_world_from_dimension(&Dimension::OVERWORLD);
    let seen = saved(&replayed_world, &[A]).await;
    assert_once(&seen, &old, "the old crystals after the replay");
    assert_once(&seen, &new, "the new crystals after the replay");
    close_levels(&replayed).await;

    let before = crate::entity::ai::test_support::server(&without).await?;
    assert_eq!(diamonds_in_player_file(&before, "Journaled")?, 9);
    let before_world = before.get_world_from_dimension(&Dimension::OVERWORLD);
    assert!(
        !saved(&before_world, &[A]).await.contains(&new[0]),
        "without the journal the new crystals are there"
    );
    close_levels(&before).await;
    Ok(())
}

/// A server with regions over `A`, core roots and region loops (the autosave cuts save the
/// players then).
async fn cut_server(
    folder: &tempfile::TempDir,
) -> Result<(Arc<Server>, Arc<World>), Box<dyn std::error::Error>> {
    let server = crate::entity::ai::test_support::server(folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    prepare(&world, &[A]).await;
    world.enable_regions(RegionizerConfig::default())?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(config(Duration::from_secs(10))));
    assert!(server.autosave_cut_saves_players());
    Ok((server, world))
}

async fn autosave(server: &Arc<Server>) {
    let ticket = server.request_autosave_cut();
    server.autosave_entities_cut(ticket).await;
}

/// s12t review fix (B1, deterministic pickup): a cut journals and writes the entity records
/// it serialized, not the newer ones a later cut put into the same chunk meanwhile. Cut A
/// serializes the player (no diamonds) and the diamonds on the ground and pauses; the player
/// picks them up and cut B serializes the empty ground; A then commits its journal and is
/// killed. The server started from those files has the diamonds once (on the ground, as in A):
/// with the shared chunk (before the fix) A's journal had A's player next to B's empty
/// ground, and the diamonds were gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_writes_its_own_entity_records_not_a_later_cuts() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let (server, world) = cut_server(&folder).await?;
    let player = server
        .spawn_simulated_player_with_persistence(
            &world,
            "Conserver",
            spot(A, 0.0),
            GameMode::Survival,
            true,
        )
        .await?;
    drop_diamonds(&server, &world, A, spot(A, 8.0), 5, 255).await?;

    let (reached_tx, reached) = tokio::sync::oneshot::channel();
    let (resume, resume_rx) = tokio::sync::oneshot::channel();
    *server
        .save_cut_state
        .hooks
        .pause_after_cut
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some((reached_tx, resume_rx));
    let cut_a = {
        let server = server.clone();
        tokio::spawn(async move { autosave(&server).await })
    };
    tokio::time::timeout(Duration::from_secs(30), reached).await??;

    // The pickup, then cut B's serialization of the same chunk.
    player.set_held_item(Hand::Right, ItemStack::new(5, &Item::DIAMOND))?;
    {
        let (server, world) = (server.clone(), world.clone());
        tokio::task::spawn_blocking(move || {
            server.plugin_manager.run_as_core_root(&server, || {
                let _ = crate::server::regions::access::ensure(
                    crate::server::regions::access::Target::Chunk(world.clone(), A),
                    crate::server::regions::access::Access::Write,
                );
                for entity in world.entities.load().iter() {
                    if entity.get_item_entity().is_some() {
                        entity.get_entity().remove();
                    }
                }
                let _ = world.snapshot_entities(&|_| false);
            });
        })
        .await?;
    };
    server
        .save_cut_state
        .hooks
        .kill_after_journal
        .store(true, Ordering::Release);
    let _ = resume.send(());
    tokio::time::timeout(Duration::from_secs(30), cut_a).await??;
    let root = folder.path();
    assert!(
        root.join(super::super::cut_journal::FILE_NAME).exists(),
        "cut A committed no journal"
    );
    let killed = tempfile::tempdir()?;
    copy_folder(root, killed.path())?;
    player.disconnect().await?;
    crate::shutdown_server(&server, None, &TaskTracker::new()).await;
    drop(world);

    let replayed = crate::entity::ai::test_support::server(&killed).await?;
    let replayed_world = replayed.get_world_from_dimension(&Dimension::OVERWORLD);
    let in_file = diamonds_in_player_file(&replayed, "Conserver")?;
    let on_ground = saved_ground_diamonds(&replayed_world, &[A]).await;
    assert_eq!(
        (in_file, on_ground),
        (0, 5),
        "cut A's player and ground after the replay"
    );
    close_levels(&replayed).await;
    Ok(())
}

/// s12t review fix (B3): a cut whose entity write or player data write fails keeps its
/// journal (a kill then is written again at the start), and the next cut that writes replaces
/// it; a cut whose journal cannot be committed writes nothing (and deletes an older journal,
/// which its own data supersedes); the next cut writes everything.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_cut_write_keeps_its_journal_until_a_later_cut_writes() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let (server, world) = cut_server(&folder).await?;
    let player = server
        .spawn_simulated_player_with_persistence(
            &world,
            "Failing",
            spot(A, 1.0),
            GameMode::Survival,
            true,
        )
        .await?;
    let root = folder.path();
    let journal = root.join(super::super::cut_journal::FILE_NAME);
    let hooks = &server.save_cut_state.hooks;

    // The entity write fails: the player file is written, the journal stays.
    player.set_held_item(Hand::Right, ItemStack::new(7, &Item::DIAMOND))?;
    let new = crystals(&world, A, 2);
    hooks.fail_entity_writes.store(true, Ordering::Release);
    autosave(&server).await;
    hooks.fail_entity_writes.store(false, Ordering::Release);
    assert!(journal.exists(), "the journal of the failed cut is gone");
    assert_eq!(diamonds_in_player_file(&server, "Failing")?, 7);
    let killed = tempfile::tempdir()?;
    copy_folder(root, killed.path())?;

    // The player data write fails: nothing of the player is written, the journal stays.
    player.set_held_item(Hand::Right, ItemStack::new(11, &Item::DIAMOND))?;
    let fail_data = server.player_data_storage.fail_data_writes.clone();
    fail_data.store(true, Ordering::Release);
    autosave(&server).await;
    fail_data.store(false, Ordering::Release);
    assert!(
        journal.exists(),
        "the journal of the failed player write is gone"
    );
    assert_eq!(diamonds_in_player_file(&server, "Failing")?, 7);

    // The journal commit fails: nothing is written, no journal is left.
    player.set_held_item(Hand::Right, ItemStack::new(13, &Item::DIAMOND))?;
    hooks.fail_journal_commit.store(true, Ordering::Release);
    autosave(&server).await;
    hooks.fail_journal_commit.store(false, Ordering::Release);
    assert!(!journal.exists(), "a stale journal stayed");
    assert_eq!(diamonds_in_player_file(&server, "Failing")?, 7);

    // The next cut writes everything and deletes its journal.
    autosave(&server).await;
    assert!(!journal.exists(), "the journal of a written cut stayed");
    assert_eq!(diamonds_in_player_file(&server, "Failing")?, 13);
    player.disconnect().await?;
    crate::shutdown_server(&server, None, &TaskTracker::new()).await;
    drop(world);

    // A kill after the failed entity write: the start writes that cut's entities.
    let replayed = crate::entity::ai::test_support::server(&killed).await?;
    assert!(
        !killed
            .path()
            .join(super::super::cut_journal::FILE_NAME)
            .exists()
    );
    assert_eq!(diamonds_in_player_file(&replayed, "Failing")?, 7);
    let replayed_world = replayed.get_world_from_dimension(&Dimension::OVERWORLD);
    let seen = saved(&replayed_world, &[A]).await;
    assert_once(
        &seen,
        &new,
        "the crystals of the cut whose entity write failed",
    );
    close_levels(&replayed).await;
    Ok(())
}

/// s12t review fix: a departed player that a cut does not serialize (its region was left out
/// of the saves after it departed) is not marked saved by that cut: its quit writes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_departed_player_a_cut_leaves_out_is_given_back_to_its_quit() -> TestResult {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let _state = ShutdownStateGuard;
    let folder = tempfile::tempdir()?;
    let (server, world) = cut_server(&folder).await?;
    let simulated = server
        .spawn_simulated_player_with_persistence(
            &world,
            "LeftOut",
            spot(A, 1.0),
            GameMode::Survival,
            true,
        )
        .await?;
    let player = simulated.player().clone();
    server.depart(&player);
    let region = world
        .regions()
        .and_then(|regions| regions.owner_id(A))
        .ok_or("A has no region")?;
    super::exclude_regions(&[region]);
    autosave(&server).await;
    let status = server
        .save_cut_state
        .departed
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|departure| Arc::ptr_eq(&departure.player, &player))
        .map(|departure| departure.state.status.load(Ordering::Acquire))
        .ok_or("the departure is gone")?;
    assert_eq!(
        status,
        super::NOT_SAVED,
        "the cut marked a player it left out"
    );
    super::clear_excluded();
    server
        .save_cut_state
        .departed
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    close_levels(&server).await;
    Ok(())
}

/// s12t review fix (M5, m1, B1 of the first review): a login waits for a leave or another login
/// of the same player only within its bound (none from a plugin callback, which may be that
/// very leave), and two logins of one simulated name are one at a time too.
#[tokio::test]
async fn a_login_waits_for_a_session_change_only_within_its_bound() -> TestResult {
    use crate::data::player_server::{JoinRefused, ServerPlayerData};
    let folder = tempfile::tempdir()?;
    let data = ServerPlayerData::new(folder.path().join("data"), Duration::from_secs(60), true);
    let (uuid, other) = (Uuid::new_v4(), Uuid::new_v4());

    let leave = data.begin_leave(uuid);
    let start = Instant::now();
    let refused = data.begin_join(uuid, None, Duration::ZERO, || false).await;
    assert_eq!(refused.err(), Some(JoinRefused::Busy));
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "a zero wait waited"
    );
    let start = Instant::now();
    let refused = data
        .begin_join(uuid, None, Duration::from_millis(200), || false)
        .await;
    assert_eq!(refused.err(), Some(JoinRefused::Busy));
    assert!(start.elapsed() >= Duration::from_millis(200));
    drop(leave);
    let join = data
        .begin_join(uuid, Some("Twin"), Duration::ZERO, || false)
        .await
        .map_err(|refused| format!("{refused:?}"))?;

    // Another UUID with the same name (case ignored) waits for the first login.
    let refused = data
        .begin_join(other, Some("twin"), Duration::from_millis(50), || false)
        .await;
    assert_eq!(refused.err(), Some(JoinRefused::Busy));
    drop(join);
    let refused = data
        .begin_join(other, Some("twin"), Duration::ZERO, || true)
        .await;
    assert_eq!(refused.err(), Some(JoinRefused::Online));
    Ok(())
}

/// s12t review fix (M1, M2): the start writes a journal's entity chunks into the world folder
/// they name (also one that no world of the start opens, as a plugin's world), and deletes the
/// journal; if a write fails the server does not start and the journal stays; a journal that
/// cannot be decoded is moved aside. Writing a journal twice gives the same files.
#[tokio::test(flavor = "multi_thread")]
async fn the_start_writes_a_journal_into_every_world_folder_or_does_not_start() -> TestResult {
    use super::super::cut_journal;
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    close_levels(&server).await;
    drop(server);
    let root = folder.path();
    let plugin_world = root.join("plugin_world");
    let commit = |world_root: &std::path::Path| -> std::io::Result<()> {
        let chunk = pumpkin_world::chunk::ChunkEntityData::empty(0, 0, false);
        let mut record = NbtCompound::new();
        record.put_string("id", "minecraft:end_crystal".to_string());
        chunk
            .data
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(record);
        cut_journal::commit(
            root,
            &[],
            &[cut_journal::JournalWorld {
                root: world_root.to_path_buf(),
                dimension: "minecraft:overworld".to_string(),
                chunks: vec![(A, Arc::new(chunk))],
            }],
        )
    };
    let entities = |world_root: &std::path::Path| {
        pumpkin_world::level::dimension_folder(world_root, "minecraft:overworld").join("entities")
    };
    let has_files = |dir: std::path::PathBuf| {
        std::fs::read_dir(dir).is_ok_and(|mut files| files.next().is_some())
    };

    // A folder that cannot be written: no start, the journal stays.
    std::fs::write(&plugin_world, b"a file where the world folder should be")?;
    commit(&plugin_world)?;
    assert!(
        crate::entity::ai::test_support::server(&folder)
            .await
            .is_err(),
        "the server started although the journal could not be written"
    );
    assert!(
        root.join(cut_journal::FILE_NAME).exists(),
        "the journal is gone"
    );

    // Writable again: written, twice gives the same, the journal is gone.
    std::fs::remove_file(&plugin_world)?;
    for round in 0..2 {
        commit(&plugin_world)?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        assert!(!root.join(cut_journal::FILE_NAME).exists(), "round {round}");
        assert!(
            has_files(entities(&plugin_world)),
            "round {round}: nothing written"
        );
        close_levels(&server).await;
    }

    // Undecodable: moved aside, the server starts.
    std::fs::write(root.join(cut_journal::FILE_NAME), b"garbage")?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    assert!(!root.join(cut_journal::FILE_NAME).exists());
    assert!(root.join(cut_journal::BAD_FILE_NAME).exists());
    close_levels(&server).await;
    Ok(())
}
