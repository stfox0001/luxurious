use crate::world::CreatureSpawnReason;
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicI32, Ordering},
};

use pumpkin_data::{entity::EntityType, world::WorldEvent};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::{
    Difficulty,
    math::{boundingbox::BoundingBox, position::BlockPos, vector3::Vector3},
};

use crate::{
    block::entities::{
        BlockEntity,
        spawn_data::{
            SpawnData, WeightedSpawnData, add_spawned_entity, pick_weighted, play_spawn_animation,
        },
    },
    entity::{EntityBase, mob::spawn::EntitySpawnReason, r#type::check_spawn_rules},
    world::World,
};

#[derive(Clone, Copy)]
pub(crate) struct SpawnerParams {
    pub delay: i32,
    pub min_delay: i32,
    pub max_delay: i32,
    pub spawn_count: i32,
    pub spawn_range: i32,
    pub max_nearby_entities: i32,
    pub required_player_range: i32,
}

/// What a spawner creates next, and what it chooses from after that.
#[derive(Clone, Default)]
pub(crate) struct SpawnerData {
    next: Option<Arc<SpawnData>>,
    potentials: Vec<WeightedSpawnData>,
}

impl SpawnerData {
    pub(crate) fn entity_type(&self) -> Option<&'static EntityType> {
        self.next.as_ref()?.entity_type()
    }

    fn pick_next(&mut self) -> bool {
        let picked = pick_weighted(&self.potentials, |entry| entry.weight);
        let changed = picked.is_some();
        if let Some(entry) = picked {
            self.next = Some(entry.data.clone());
        }
        changed
    }

    /// Vanilla `BaseSpawner.getOrCreateNextSpawnData`.
    fn get_or_create_next(&mut self) -> Arc<SpawnData> {
        if self.next.is_none() {
            self.pick_next();
        }
        self.next.get_or_insert_default().clone()
    }
}

pub(crate) fn write_spawner_params_nbt(
    params: &SpawnerParams,
    data: &SpawnerData,
    nbt: &mut NbtCompound,
) {
    let short = |value: i32| value.min(i32::from(i16::MAX)) as i16;
    if params.delay > i32::from(i16::MAX) {
        nbt.put_int("Paper.Delay", params.delay);
    }
    nbt.put_short("Delay", short(params.delay));
    if params.min_delay > i32::from(i16::MAX) || params.max_delay > i32::from(i16::MAX) {
        nbt.put_int("Paper.MinSpawnDelay", params.min_delay);
        nbt.put_int("Paper.MaxSpawnDelay", params.max_delay);
    }
    nbt.put_short("MinSpawnDelay", short(params.min_delay));
    nbt.put_short("MaxSpawnDelay", short(params.max_delay));
    nbt.put_short("SpawnCount", params.spawn_count as i16);
    nbt.put_short("SpawnRange", params.spawn_range as i16);
    nbt.put_short("MaxNearbyEntities", params.max_nearby_entities as i16);
    nbt.put_short("RequiredPlayerRange", params.required_player_range as i16);

    if let Some(next) = &data.next {
        nbt.put_compound("SpawnData", next.to_nbt());
    }
    nbt.put(
        "SpawnPotentials",
        WeightedSpawnData::list_to_nbt(&data.potentials),
    );
}

pub(crate) fn parse_spawner_nbt(nbt: &NbtCompound) -> (SpawnerParams, SpawnerData) {
    let get_num = |name: &str, default: i32| nbt.get_numeric_int(name).unwrap_or(default);
    let get_paper = |paper_name: &str, name: &str, default: i32| {
        nbt.get_numeric_int(paper_name)
            .unwrap_or_else(|| get_num(name, default))
    };

    let params = SpawnerParams {
        delay: get_paper("Paper.Delay", "Delay", MobSpawnerBlockEntity::DEFAULT_DELAY),
        min_delay: get_paper(
            "Paper.MinSpawnDelay",
            "MinSpawnDelay",
            MobSpawnerBlockEntity::DEFAULT_MIN_SPAWN_DELAY,
        ),
        max_delay: get_paper(
            "Paper.MaxSpawnDelay",
            "MaxSpawnDelay",
            MobSpawnerBlockEntity::DEFAULT_MAX_SPAWN_DELAY,
        ),
        spawn_count: get_num("SpawnCount", MobSpawnerBlockEntity::DEFAULT_SPAWN_COUNT),
        spawn_range: get_num("SpawnRange", MobSpawnerBlockEntity::DEFAULT_SPAWN_RANGE),
        max_nearby_entities: get_num(
            "MaxNearbyEntities",
            MobSpawnerBlockEntity::DEFAULT_MAX_NEARBY_ENTITIES,
        ),
        required_player_range: get_num(
            "RequiredPlayerRange",
            MobSpawnerBlockEntity::DEFAULT_REQUIRED_PLAYER_RANGE,
        ),
    };

    let next = nbt
        .get_compound("SpawnData")
        .map(SpawnData::from_nbt)
        .or_else(|| {
            let mut data = SpawnData::default();
            data.entity_to_spawn
                .put_string("id", nbt.get_string("EntityId")?.to_string());
            Some(data)
        })
        .map(Arc::new);
    let potentials = nbt.get_list("SpawnPotentials").map_or_else(
        || {
            vec![WeightedSpawnData {
                data: next.clone().unwrap_or_default(),
                weight: 1,
            }]
        },
        WeightedSpawnData::list_from_nbt,
    );

    (params, SpawnerData { next, potentials })
}

/// Vanilla `BaseSpawner.delay`. `on_reset` gets whether the next entity was chosen anew.
fn reset_spawner_delay(
    delay: &AtomicI32,
    params: &SpawnerParams,
    data: &Mutex<SpawnerData>,
    on_reset: &impl Fn(bool),
) {
    delay.store(
        if params.max_delay <= params.min_delay {
            params.min_delay
        } else {
            params.min_delay + rand::random_range(0..params.max_delay - params.min_delay)
        },
        Ordering::Relaxed,
    );
    let changed = data
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pick_next();
    on_reset(changed);
}

fn is_near_player(world: &World, position: BlockPos, required_player_range: i32) -> bool {
    let center = position.to_centered_f64();
    let range = f64::from(required_player_range);
    // Vanilla `hasNearbyAlivePlayer`: a negative range means any distance.
    world.players.load().iter().any(|p| {
        p.gamemode.load() != pumpkin_util::GameMode::Spectator
            && p.living_entity.health.load() > 0.0
            && (range < 0.0
                || p.get_entity().pos.load().squared_distance_to_vec(&center) < range * range)
    })
}

/// Vanilla `BaseSpawner.serverTick`.
#[expect(clippy::too_many_lines)]
pub(crate) fn tick_spawner(
    world: &Arc<World>,
    position: BlockPos,
    delay: &AtomicI32,
    params: &SpawnerParams,
    data: &Mutex<SpawnerData>,
    on_reset: impl Fn(bool),
) {
    if params.spawn_count <= 0
        || params.max_nearby_entities <= 0
        || !world.level_info.load().game_rules.spawner_blocks_work
        || !is_near_player(world, position, params.required_player_range)
    {
        return;
    }

    let reset = || reset_spawner_delay(delay, params, data, &on_reset);
    if delay.load(Ordering::Relaxed) < -1 {
        reset();
    }
    if delay.load(Ordering::Relaxed) > 0 {
        delay.fetch_sub(1, Ordering::Relaxed);
        return;
    }

    let spawn_data = data
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_create_next();
    let Some(entity_type) = spawn_data.entity_type() else {
        reset();
        return;
    };
    let mut attempted = false;
    for _ in 0..params.spawn_count {
        let spawn_pos = spawn_data.spawn_pos(position, params.spawn_range);
        if !world.is_space_empty(entity_type.get_spawn_bounding_box(
            spawn_pos.x,
            spawn_pos.y,
            spawn_pos.z,
        )) {
            continue;
        }
        let spawn_block_pos = BlockPos::floored_v(spawn_pos);
        let custom_rules = spawn_data.custom_rules_allow(world, &spawn_block_pos);
        let allowed = custom_rules.map_or_else(
            || {
                check_spawn_rules(
                    entity_type,
                    world.as_ref(),
                    &spawn_block_pos,
                    world.is_thundering(),
                    EntitySpawnReason::Spawner,
                )
            },
            |allowed| {
                allowed
                    && (entity_type.category.is_friendly
                        || world.level_info.load().difficulty != Difficulty::Peaceful)
            },
        );
        if !allowed {
            continue;
        }
        if let Some(abort) = world.pre_spawn_refused(
            entity_type,
            spawn_pos,
            CreatureSpawnReason::Spawner,
            Some(position),
            None,
        ) {
            attempted = true;
            if abort {
                break;
            }
            continue;
        }

        if nearby_entities(world, position, params.spawn_range, entity_type)
            >= params.max_nearby_entities as usize
        {
            reset();
            return;
        }
        let entity = spawn_data.create_entity(entity_type, spawn_pos, world);
        if let Some(mob) = entity.get_mob() {
            if custom_rules.is_none() && !mob.check_spawn_rules(world.as_ref())
                || !mob.check_spawn_obstruction(world.as_ref())
            {
                continue;
            }
            spawn_data.finalize(&entity, world, EntitySpawnReason::Spawner);
            spawn_data.equip(&entity, world);
        }

        attempted = true;
        if world.with_unplaced_entity(&entity, || {
            world.cancelled_by_plugin(|| {
                crate::plugin::api::events::entity::spawner_spawn::SpawnerSpawnEvent::new(
                    entity.get_entity().entity_id,
                    position,
                )
            })
        }) {
            continue;
        }
        if !add_spawned_entity(&entity, world, crate::world::CreatureSpawnReason::Spawner) {
            reset();
            return;
        }
        world.sync_world_event(WorldEvent::ParticlesMobblockSpawn, position, 0);
        play_spawn_animation(&entity, world);
    }
    if attempted {
        reset();
    }
}

fn nearby_entities(
    world: &World,
    position: BlockPos,
    spawn_range: i32,
    entity_type: &'static EntityType,
) -> usize {
    let inflate = f64::from(spawn_range);
    let search_box = BoundingBox::new(
        Vector3::new(
            f64::from(position.0.x) - inflate,
            f64::from(position.0.y) - inflate,
            f64::from(position.0.z) - inflate,
        ),
        Vector3::new(
            f64::from(position.0.x + 1) + inflate,
            f64::from(position.0.y + 1) + inflate,
            f64::from(position.0.z + 1) + inflate,
        ),
    );
    world
        .get_entities_of_type_at_box(&search_box, |found| found == entity_type)
        .len()
}

pub struct MobSpawnerBlockEntity {
    pub position: BlockPos,
    pub delay: AtomicI32,
    pub max_delay: i32,
    pub min_delay: i32,
    pub spawn_count: i32,
    pub spawn_range: i32,
    pub max_nearby_entities: i32,
    pub required_player_range: i32,
    spawn_data: Mutex<SpawnerData>,
}

impl MobSpawnerBlockEntity {
    pub const ID: &'static str = "minecraft:mob_spawner";
    pub const DEFAULT_DELAY: i32 = 20;
    pub const DEFAULT_MAX_SPAWN_DELAY: i32 = 800;
    pub const DEFAULT_MIN_SPAWN_DELAY: i32 = 200;
    pub const DEFAULT_SPAWN_COUNT: i32 = 4;
    pub const DEFAULT_SPAWN_RANGE: i32 = 4;
    pub const DEFAULT_MAX_NEARBY_ENTITIES: i32 = 6;
    pub const DEFAULT_REQUIRED_PLAYER_RANGE: i32 = 16;

    #[must_use]
    pub fn new(position: BlockPos, entity_type: Option<&'static EntityType>) -> Self {
        Self {
            position,
            delay: AtomicI32::new(Self::DEFAULT_DELAY),
            max_delay: Self::DEFAULT_MAX_SPAWN_DELAY,
            min_delay: Self::DEFAULT_MIN_SPAWN_DELAY,
            spawn_count: Self::DEFAULT_SPAWN_COUNT,
            spawn_range: Self::DEFAULT_SPAWN_RANGE,
            max_nearby_entities: Self::DEFAULT_MAX_NEARBY_ENTITIES,
            required_player_range: Self::DEFAULT_REQUIRED_PLAYER_RANGE,
            spawn_data: Mutex::new(SpawnerData {
                next: entity_type
                    .map(|entity_type| Arc::new(SpawnData::from_entity_type(entity_type))),
                potentials: Vec::new(),
            }),
        }
    }

    fn params(&self) -> SpawnerParams {
        SpawnerParams {
            delay: self.delay.load(Ordering::Relaxed),
            min_delay: self.min_delay,
            max_delay: self.max_delay,
            spawn_count: self.spawn_count,
            spawn_range: self.spawn_range,
            max_nearby_entities: self.max_nearby_entities,
            required_player_range: self.required_player_range,
        }
    }

    pub fn write_spawner_nbt(&self, nbt: &mut NbtCompound) {
        let data = self
            .spawn_data
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        write_spawner_params_nbt(&self.params(), &data, nbt);
    }

    pub fn set_entity_type(&self, entity_type: &'static EntityType) {
        let mut data = self
            .spawn_data
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut next = SpawnData::clone(&data.get_or_create_next());
        next.set_entity_type(entity_type);
        *data = SpawnerData {
            next: Some(Arc::new(next)),
            potentials: Vec::new(),
        };
    }

    #[must_use]
    pub fn entity_type(&self) -> Option<&'static EntityType> {
        self.spawn_data
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entity_type()
    }
}

impl BlockEntity for MobSpawnerBlockEntity {
    fn resource_location(&self) -> &'static str {
        Self::ID
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        tick_spawner(
            world,
            self.position,
            &self.delay,
            &self.params(),
            &self.spawn_data,
            |next_changed| {
                if next_changed && let Some(block_entity) = world.get_block_entity(&self.position) {
                    world.update_block_entity(&block_entity);
                }
                world.add_synced_block_event(self.position, 1, 0);
            },
        );
    }

    fn from_nbt(nbt: &pumpkin_nbt::compound::NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let (params, data) = parse_spawner_nbt(nbt);
        Self {
            position,
            delay: AtomicI32::new(params.delay),
            max_delay: params.max_delay,
            min_delay: params.min_delay,
            spawn_count: params.spawn_count,
            spawn_range: params.spawn_range,
            max_nearby_entities: params.max_nearby_entities,
            required_player_range: params.required_player_range,
            spawn_data: Mutex::new(data),
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.write_spawner_nbt(nbt);
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut final_nbt = NbtCompound::new();
        self.write_spawner_nbt(&mut final_nbt);
        final_nbt.child_tags.remove("SpawnPotentials");
        Some(final_nbt)
    }

    fn bedrock_block_actor_data(
        &self,
        _state_id: pumpkin_data::BlockStateId,
    ) -> Option<NbtCompound> {
        let entity_id = self.entity_type().map_or_else(String::new, |et| {
            super::bedrock::bedrock_item_name(et.resource_name)
        });
        Some(
            super::bedrock::BedrockBlockActorBuilder::new("MobSpawner", self.position)
                .movable(false)
                .put_string("EntityIdentifier", entity_id)
                .put_short("Delay", self.delay.load(Ordering::Relaxed) as i16)
                .put_short("MinSpawnDelay", self.min_delay as i16)
                .put_short("MaxSpawnDelay", self.max_delay as i16)
                .put_short("SpawnCount", self.spawn_count as i16)
                .put_short("MaxNearbyEntities", self.max_nearby_entities as i16)
                .put_short("RequiredPlayerRange", self.required_player_range as i16)
                .put_short("SpawnRange", self.spawn_range as i16)
                .put_float("DisplayEntityWidth", 0.8)
                .put_float("DisplayEntityHeight", 1.8)
                .put_float("DisplayEntityScale", 1.0)
                .finish(),
        )
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
