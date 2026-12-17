use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};

use pumpkin_data::entity::EntityType;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::chunk::ChunkHeightmapType;
use rand::RngExt;
use rand::seq::IndexedRandom;
use uuid::Uuid;

use crate::entity::EntityBase;
use crate::entity::mob::equipment::RegionalDifficulty;
use crate::entity::mob::spawn::{EntitySpawnReason, finalize_spawn};
use crate::entity::r#type::{check_spawn_rules, from_type};
use crate::world::World;
use crate::world::natural_spawner::is_valid_empty_spawn_block;

const SPAWN_DELAY: i32 = 12_000;
const SPAWN_CHANCE: f64 = 0.2;
const LOADED_RADIUS: i32 = 10;
const VILLAGE_SECTION_DISTANCE: i32 = 2;

/// Sends pillager patrols past players.
#[derive(Default)]
pub struct PatrolSpawner {
    next_tick: AtomicI32,
}

impl PatrolSpawner {
    /// Whether this tick's [`Self::tick`] may pick a player (its timer runs out): only then do
    /// free region loops run the special spawners as a core root (S9).
    pub(crate) fn may_pick(&self, world: &World, spawn_enemies: bool) -> bool {
        // The timer runs without players too, but only a player can be picked.
        spawn_enemies
            && world.level_info.load().game_rules.spawn_patrols
            && !world.players.load().is_empty()
            && self.next_tick.load(Relaxed) - 1 <= 0
    }

    pub fn tick(&self, world: &Arc<World>, spawn_enemies: bool) {
        if !spawn_enemies || !world.level_info.load().game_rules.spawn_patrols {
            return;
        }
        let mut rng = rand::rng();
        // Vanilla 26.3 `PatrolSpawner.tick`: the timer counts down every tick (players or not),
        // then daylight, the 1 in 5 roll, a random player that is no spectator and no village
        // nearby; there is no day-count gate.
        if self.next_tick.fetch_sub(1, Relaxed) - 1 > 0 {
            return;
        }
        self.next_tick
            .fetch_add(SPAWN_DELAY + rng.random_range(0..1200), Relaxed);
        if !world.is_bright_outside() || rng.random::<f64>() >= SPAWN_CHANCE {
            return;
        }
        let players = world.players.load();
        let Some(player) = players.choose(&mut rng).filter(|p| !p.is_spectator()) else {
            return;
        };
        world.special_spawner_picks(player);
        let player_pos = player.get_entity().block_pos.load();
        if world.is_close_to_village(&player_pos, VILLAGE_SECTION_DISTANCE) {
            return;
        }
        let mut offset = || {
            let distance = 24 + rng.random_range(0..24);
            if rng.random::<bool>() {
                -distance
            } else {
                distance
            }
        };
        let (x, z) = (offset(), offset());
        let mut pos = player_pos.offset(Vector3::new(x, 0, z));
        if !world.has_chunks_at(
            pos.0.x - LOADED_RADIUS,
            pos.0.z - LOADED_RADIUS,
            pos.0.x + LOADED_RADIUS,
            pos.0.z + LOADED_RADIUS,
        ) || !world.can_pillager_patrol_spawn(&pos)
        {
            return;
        }
        let difficulty = RegionalDifficulty::at(world, pos.to_f64()).effective_difficulty;
        let group_size = difficulty.ceil() as i32 + 1;
        for member in 0..group_size {
            let heightmap = ChunkHeightmapType::MotionBlockingNoLeaves;
            pos.0.y = world.get_heightmap_height(heightmap, pos.0.x, pos.0.z) + 1;
            if !spawn_member(world, &pos, member == 0) && member == 0 {
                break;
            }
            pos.0.x += rng.random_range(0..5) - rng.random_range(0..5);
            pos.0.z += rng.random_range(0..5) - rng.random_range(0..5);
        }
    }
}

fn spawn_member(world: &Arc<World>, pos: &BlockPos, is_leader: bool) -> bool {
    let pillager = &EntityType::PILLAGER;
    if !is_valid_empty_spawn_block(world.as_ref(), world.get_block_state(pos), pillager)
        || !check_spawn_rules(
            pillager,
            world.as_ref(),
            pos,
            false,
            EntitySpawnReason::Patrol,
        )
    {
        return false;
    }
    // Vanilla looks for the target before it moves the leader to its place.
    let entity = from_type(pillager, Vector3::default(), world, Uuid::new_v4());
    if is_leader && let Some(leader) = entity.get_mob().and_then(|m| m.as_patrolling_monster()) {
        leader.set_patrol_leader(true);
        leader.find_patrol_target();
    }
    entity.get_entity().set_pos(Vector3::new(
        f64::from(pos.0.x),
        f64::from(pos.0.y),
        f64::from(pos.0.z),
    ));
    finalize_spawn(&entity, world, EntitySpawnReason::Patrol, None);
    world.spawn_entity(entity);
    true
}
