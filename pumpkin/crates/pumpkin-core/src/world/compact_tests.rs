//! Real ticks in a single owned region. Kept out of the golden scenarios and their files.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use pumpkin_data::game_rules::{GameRule, GameRuleValue};
use pumpkin_data::{Block, dimension::Dimension, entity::EntityType};
use pumpkin_util::lith;
use pumpkin_util::math::{position::BlockPos, vector2::Vector2, vector3::Vector3};
use pumpkin_world::world::BlockFlags;

use crate::entity::ai::brain::Brain;
use crate::entity::living::COMPACT_MOB_HITS;
use crate::entity::passive::villager::VillagerEntity;
use crate::entity::{Entity, EntityBase, RemovalReason};
use crate::server::Server;
use crate::world::{World, probe::LITH_SWITCHES};

type Error = Box<dyn std::error::Error>;
const MODES: [&str; 2] = ["off", "mob"];

struct Restore(Vec<bool>);

impl Restore {
    fn save() -> Self {
        Self(lith::ALL.iter().map(|s| s.on()).collect())
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        for (switch, &on) in lith::ALL.iter().zip(&self.0) {
            switch.set(on);
        }
    }
}

fn set_mode(mode: usize) {
    lith::COMPACT_MOB_TICK.set(mode != 0);
    // Other identity tests call set_all(true) on exit, including opt-in sampling.
    lith::DENSE_VILLAGER_PUSH.set(false);
}

fn activity(start: u64, mode: usize) -> u64 {
    let hits = COMPACT_MOB_HITS.load(Relaxed) - start;
    assert_eq!(hits > 0, mode != 0, "{}: {hits} compact mob turns", MODES[mode]);
    hits
}

fn pen(world: &Arc<World>, half: i32) {
    let mut chunks = Vec::new();
    {
        let mut forced = world.forced_chunks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for x in -2..=2 {
            for z in -2..=2 {
                let chunk = Vector2::new(x, z);
                world.level.loaded_chunks.insert(chunk, pumpkin_world::chunk::ChunkData::empty_sync(x, z));
                forced.insert(chunk);
                chunks.push(chunk);
            }
        }
    }
    world.level.mark_chunks_as_newly_watched(&chunks);
    let outer = -half - 1..=half;
    for x in outer.clone() {
        for z in outer.clone() {
            let edge = !(-half..half).contains(&x) || !(-half..half).contains(&z);
            for y in 63..=if edge { 65 } else { 63 } {
                let block = if y == 63 { &Block::GRASS_BLOCK } else { &Block::STONE };
                world.set_block_state(
                    &BlockPos::new(x, y, z),
                    block.default_state.id,
                    BlockFlags::NOTIFY_LISTENERS
                        | BlockFlags::UPDATE_KNOWN_SHAPE
                        | BlockFlags::SKIP_DROPS
                        | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK
                        | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK,
                );
            }
        }
    }
}

async fn crowd(
    folder: &tempfile::TempDir,
    first: i32,
    live_brains: bool,
    mode: usize,
) -> Result<(Arc<Server>, Arc<World>), Error> {
    let server = crate::entity::ai::test_support::server(folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    set_mode(mode);
    for (rule, value) in [
        (GameRule::RandomTickSpeed, GameRuleValue::Int(0)),
        (GameRule::MaxEntityCramming, GameRuleValue::Int(0)),
        (GameRule::SpawnMobs, GameRuleValue::Bool(false)),
        (GameRule::SpawnPatrols, GameRuleValue::Bool(false)),
        (GameRule::SpawnPhantoms, GameRuleValue::Bool(false)),
        (GameRule::SpawnWanderingTraders, GameRuleValue::Bool(false)),
        (GameRule::AdvanceWeather, GameRuleValue::Bool(false)),
    ] {
        assert!(world.set_game_rule(&rule, value));
    }
    let (width, half) = if live_brains { (30, 6) } else { (12, 3) };
    pen(&world, half);
    let regions = world.enable_regions(crate::server::regions::regionizer::RegionizerConfig::default())
        .expect("default regions");
    assert_eq!(regions.region_count(), 1);

    // Fixed lattice, seeded small offsets. Force both section and registry order to matter.
    let mut seed = 0xa39b_f02d_u32;
    let mut coordinate = |i: i32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let jitter = (f64::from(seed >> 24) - 127.5) / 4096.0;
        if live_brains {
            (f64::from(i) + 0.5) * f64::from(half * 2) / f64::from(width) - f64::from(half) + jitter
        } else {
            // A villager is 0.6 blocks wide. Keep its entire initial box out of
            // the wall, not just its centre. Inside, pairs still overlap normally.
            (2.0 * f64::from(i) / f64::from(width - 1) - 1.0) * (f64::from(half) - 0.55)
                + jitter
        }
    };
    for i in 0..width * width {
        let pos = Vector3::new(coordinate(i % width), 64.0, coordinate(i / width));
        let entity = Entity::from_uuid_with_id(
            first + i,
            uuid::Uuid::from_u128(0x12_0000 + i as u128),
            world.clone(),
            pos,
            &EntityType::VILLAGER,
        );
        entity.yaw.store(0.0);
        if !live_brains {
            // Keep incidental environment damage/knockback from changing this
            // travel-and-push comparison. Villager pushability is unchanged.
            entity.set_invulnerable(true);
        }
        let villager = VillagerEntity::new(entity);
        if !live_brains {
            // NoAI would skip travel. Remove only random steering/sensors, not the AI
            // dispatcher, movement, block collisions, push, or ordered region turns.
            villager.mob_entity.set_brain(Brain::default());
        }
        assert!(world.spawn_entity(villager));
    }
    world.flush_block_updates();
    Ok((server, world))
}

fn step(server: &Arc<Server>) {
    server.tick_rate_manager.tick();
    server.tick();
    server.update_tick_times(50_000_000);
}

fn check_region(world: &World, expected: usize) {
    let regions = world.regions().expect("region scope");
    assert_eq!(regions.region_count(), 1);
    assert!(regions.regions()[0].region_tick.load(Relaxed) > 0);
    assert_eq!(world.entities.load().len(), expected);
}

fn check_identity_crowd(
    registered: &[Arc<dyn EntityBase>],
    entities: &[Arc<dyn EntityBase>],
    name: &str,
    tick: usize,
) {
    if entities.len() == registered.len() {
        return;
    }
    let missing = registered
        .iter()
        .filter(|mob| !entities.iter().any(|live| Arc::ptr_eq(mob, live)))
        .map(|mob| {
            let base = mob.get_entity();
            let reason = match base.removal_reason.load() {
                None => "not marked removed",
                Some(RemovalReason::Killed) => "killed",
                Some(RemovalReason::Discarded) => "discarded",
                Some(RemovalReason::UnloadedToChunk) => "unloaded to chunk",
                Some(RemovalReason::UnloadedWithPlayer) => "unloaded with player",
                Some(RemovalReason::ChangedDimension) => "changed dimension",
            };
            (base.entity_id, base.pos.load(), base.chunk_pos.load(),
                mob.get_living_entity().map(|living| living.health.load()), reason)
        })
        .collect::<Vec<_>>();
    assert_eq!(entities.len(), registered.len(), "{name} tick {tick}: missing {missing:?}");
}

#[tokio::test]
async fn compact_crowd_pos_motion_200_ticks() -> Result<(), Error> {
    let _serial = LITH_SWITCHES.lock().await;
    let _restore = Restore::save();
    let first = Entity::reserve_ids(144);
    let mut reference = Vec::with_capacity(200 * 144);
    for (mode, name) in MODES.iter().enumerate() {
        let folder = tempfile::tempdir()?;
        let (server, world) = crowd(&folder, first, false, mode).await?;
        let registered = world.entities.load_full();
        assert_eq!(registered.len(), 144, "{name}: initial crowd");
        let start = COMPACT_MOB_HITS.load(Relaxed);
        for tick in 0..200 {
            step(&server);
            let entities = world.entities.load();
            check_identity_crowd(&registered, &entities, name, tick + 1);
            for (slot, mob) in entities.iter().enumerate() {
                let base = mob.get_entity();
                assert_eq!(
                    base.entity_id, registered[slot].get_entity().entity_id,
                    "{name}: tick {}, registry slot {slot}", tick + 1,
                );
                let p = base.pos.load();
                let v = base.velocity.load();
                let frame = (base.entity_id, [p.x, p.y, p.z, v.x, v.y, v.z].map(f64::to_bits));
                if mode == 0 {
                    reference.push(frame);
                } else {
                    assert_eq!(frame, reference[tick * 144 + slot], "{name}: tick {}, slot {slot}", tick + 1);
                }
            }
        }
        check_region(&world, 144);
        let hits = activity(start, mode);
        eprintln!("compact identity {name}: 200 ticks x 144, mob={hits}");
        server.shutdown().await;
    }
    assert!(reference[..144].iter().zip(&reference[144..288])
        .any(|(a, b)| a.1[..3] != b.1[..3]), "crowd did not travel");
    Ok(())
}

#[tokio::test]
#[ignore = "timing: 900 live-brain villagers, --ignored --nocapture"]
async fn compact_900_villagers() -> Result<(), Error> {
    let _serial = LITH_SWITCHES.lock().await;
    let _restore = Restore::save();
    let first = Entity::reserve_ids(900);
    let ticks = |key, default| std::env::var(key).ok()
        .and_then(|s| s.parse::<u32>().ok()).filter(|&n| n > 0).unwrap_or(default);
    let warm = ticks("LUX_COMPACT_WARM", 20);
    let measured = ticks("LUX_COMPACT_TICKS", 60);
    let mut times = [[0.0; 4]; 2];
    eprintln!("compact 900: one region, 12x12 grass, normal AI, cramming off, warm={warm} timed={measured}");
    // Both modes go first twice. Reverse the first half's ordering in the second.
    for (round, order) in [[0, 1], [1, 0], [1, 0], [0, 1]].into_iter().enumerate() {
        for mode in order {
            let folder = tempfile::tempdir()?;
            let (server, world) = crowd(&folder, first, true, mode).await?;
            for _ in 0..warm {
                step(&server);
            }
            let start = COMPACT_MOB_HITS.load(Relaxed);
            let begin = Instant::now();
            for _ in 0..measured {
                step(&server);
            }
            let ms = begin.elapsed().as_secs_f64() * 1000.0 / f64::from(measured);
            times[mode][round] = ms;
            let hits = activity(start, mode);
            check_region(&world, 900);
            eprintln!("compact 900: round={} {} {ms:.4} ms/tick mob={hits}",
                round + 1, MODES[mode]);
            server.shutdown().await;
        }
    }
    for (name, mut values) in MODES.iter().zip(times) {
        values.sort_by(f64::total_cmp);
        eprintln!("compact 900: {name} median {:.4} ms/tick", (values[1] + values[2]) * 0.5);
    }
    Ok(())
}
