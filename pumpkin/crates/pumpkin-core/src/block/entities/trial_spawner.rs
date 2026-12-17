use std::sync::{Arc, Mutex};

use pumpkin_data::block_properties::{TrialSpawnerLikeProperties, TrialSpawnerState};
use pumpkin_data::effect::StatusEffect;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::potion::Effect;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::trial_spawner::TrialSpawnerKey;
use pumpkin_data::world::WorldEvent;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::Difficulty;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use rand::RngExt;
use uuid::Uuid;

use super::BlockEntity;
use super::spawn_data::{SpawnData, WeightedSpawnData, add_spawned_entity, pick_weighted};
use crate::entity::item::ItemEntity;
use crate::entity::mob::spawn::EntitySpawnReason;
use crate::entity::player::Player;
use crate::entity::r#type::check_spawn_rules;
use crate::entity::{Entity, EntityBase};
use crate::plugin::api::events::block::block_dispense_loot::BlockDispenseLootEvent;
use crate::world::World;

/// Flame particle type used by trial spawners for world events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrialSpawnerFlameParticle {
    Normal = 0,
    Ominous = 1,
}

impl TrialSpawnerFlameParticle {
    #[must_use]
    pub const fn encode(self) -> i32 {
        self as i32
    }

    #[must_use]
    pub const fn decode(data: i32) -> Self {
        if data == 1 {
            Self::Ominous
        } else {
            Self::Normal
        }
    }
}

/// Player detector strategies for the trial spawner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PlayerDetector {
    #[default]
    NoCreativePlayers,
    IncludingCreativePlayers,
    Sheep,
}

impl PlayerDetector {
    /// Players in range, and with `require_line_of_sight` only the ones the block at `pos` sees.
    #[must_use]
    pub fn detect(
        self,
        world: &World,
        pos: BlockPos,
        range: f64,
        require_line_of_sight: bool,
    ) -> Vec<Uuid> {
        let center = pos.to_centered_f64();
        let sees =
            |eye: Vector3<f64>| !require_line_of_sight || in_line_of_sight(world, center, eye);

        match self {
            Self::NoCreativePlayers | Self::IncludingCreativePlayers => world
                .players
                .load()
                .iter()
                .filter(|player| {
                    let mode = player.gamemode.load();
                    block_distance_squared(player.get_entity().block_pos.load(), pos)
                        < range * range
                        && mode != pumpkin_util::GameMode::Spectator
                        && (mode != pumpkin_util::GameMode::Creative
                            || self == Self::IncludingCreativePlayers)
                        && sees(player.eye_position())
                })
                .map(|player| player.gameprofile.id)
                .collect(),
            Self::Sheep => {
                let area = BoundingBox::from_block(&pos).expand(range, range, range);
                world
                    .get_entities_of_type_at_box(&area, |found| found == &EntityType::SHEEP)
                    .iter()
                    .map(|sheep| sheep.get_entity())
                    .filter(|sheep| sheep.is_alive() && sees(sheep.get_eye_pos()))
                    .map(|sheep| sheep.entity_uuid)
                    .collect()
            }
        }
    }
}

pub(super) fn uuids_from_nbt(nbt: &NbtCompound, name: &str) -> impl Iterator<Item = Uuid> {
    nbt.get_list(name)
        .unwrap_or_default()
        .iter()
        .filter_map(|tag| match tag {
            NbtTag::IntArray(parts) => {
                let parts: [i32; 4] = parts.as_slice().try_into().ok()?;
                Some(Uuid::from_u128(parts.iter().fold(0, |value, part| {
                    value << 32 | u128::from(part.cast_unsigned())
                })))
            }
            NbtTag::String(text) => Uuid::parse_str(text).ok(),
            _ => None,
        })
}

pub(super) fn uuids_to_nbt<'a>(uuids: impl IntoIterator<Item = &'a Uuid>) -> NbtTag {
    let parts = |uuid: &Uuid| {
        let value = uuid.as_u128();
        NbtTag::IntArray(
            [96, 64, 32, 0]
                .map(|shift| (value >> shift) as i32)
                .to_vec(),
        )
    };
    NbtTag::List(uuids.into_iter().map(parts).collect())
}

fn block_distance_squared(a: BlockPos, b: BlockPos) -> f64 {
    a.to_f64().squared_distance_to_vec(&b.to_f64())
}

fn in_line_of_sight(world: &World, origin: Vector3<f64>, dest: Vector3<f64>) -> bool {
    let hit = world.clip(&pumpkin_world::clip::ClipContext::new(
        dest,
        origin,
        pumpkin_world::clip::ClipBlock::Visual,
        pumpkin_world::clip::ClipFluid::None,
    ));
    hit.is_miss || hit.block_pos == BlockPos::floored_v(origin)
}

/// Vanilla `DefaultDispenseItemBehavior.spawnItem` out of the top of a trial spawner or vault.
pub(super) fn eject_upwards(world: &Arc<World>, pos: BlockPos, stack: ItemStack) {
    if stack.is_empty() {
        return;
    }
    let mut rng = rand::rng();
    let mut triangle =
        |mean: f64| (rng.random::<f64>() - rng.random::<f64>()).mul_add(0.017_227_5 * 2.0, mean);
    let velocity = Vector3::new(triangle(0.0), triangle(0.2), triangle(0.0));
    let start = pos.to_f64().add(&Vector3::new(0.5, 1.2 - 0.125, 0.5));
    let entity = Entity::new(world.clone(), start, &EntityType::ITEM);
    world.spawn_entity(Arc::new(ItemEntity::new_with_velocity(
        entity, stack, velocity, 0,
    )));
}

#[derive(Clone, Debug)]
pub struct WeightedLootTable {
    pub data: String,
    pub weight: i32,
}

/// Trial spawner configuration for a mode (normal or ominous).
#[derive(Clone, Debug)]
pub struct TrialSpawnerConfig {
    pub spawn_range: i32,
    pub total_mobs: f32,
    pub simultaneous_mobs: f32,
    pub total_mobs_added_per_player: f32,
    pub simultaneous_mobs_added_per_player: f32,
    pub ticks_between_spawn: i32,
    pub spawn_potentials: Vec<WeightedSpawnData>,
    pub loot_tables_to_eject: Vec<WeightedLootTable>,
    pub items_to_drop_when_ominous: String,
    /// The registry key or the inline tag it was read from, saved again as it was.
    source: Option<NbtTag>,
}

impl Default for TrialSpawnerConfig {
    fn default() -> Self {
        Self {
            spawn_range: 4,
            total_mobs: 6.0,
            simultaneous_mobs: 2.0,
            total_mobs_added_per_player: 2.0,
            simultaneous_mobs_added_per_player: 1.0,
            ticks_between_spawn: 40,
            spawn_potentials: Vec::new(),
            loot_tables_to_eject: Self::DEFAULT_LOOT_TABLES_TO_EJECT
                .map(|key| WeightedLootTable {
                    data: key.to_string(),
                    weight: 1,
                })
                .to_vec(),
            items_to_drop_when_ominous: Self::DEFAULT_ITEMS_TO_DROP_WHEN_OMINOUS.to_string(),
            source: None,
        }
    }
}

impl From<&pumpkin_data::trial_spawner::TrialSpawnerConfigData> for TrialSpawnerConfig {
    fn from(data: &pumpkin_data::trial_spawner::TrialSpawnerConfigData) -> Self {
        let spawn_potentials = data
            .spawn_potentials
            .iter()
            .map(|sp| {
                let entity_type = EntityType::from_name(
                    sp.entity_id
                        .strip_prefix("minecraft:")
                        .unwrap_or(sp.entity_id),
                );
                let mut spawn_data =
                    entity_type.map_or_else(SpawnData::default, SpawnData::from_entity_type);
                spawn_data.equipment = sp.equipment_loot_table.map(|loot_table| {
                    let mut cmp = NbtCompound::new();
                    cmp.put_string("loot_table", loot_table.to_string());
                    if let Some(chances) = sp.equipment_slot_drop_chances {
                        cmp.put_float("slot_drop_chances", chances);
                    }
                    cmp
                });
                WeightedSpawnData {
                    data: Arc::new(spawn_data),
                    weight: sp.weight,
                }
            })
            .collect();

        let defaults = Self::default();
        let loot_tables_to_eject = if data.loot_tables_to_eject.is_empty() {
            defaults.loot_tables_to_eject
        } else {
            data.loot_tables_to_eject
                .iter()
                .map(|lt| WeightedLootTable {
                    data: lt.loot_table.to_string(),
                    weight: lt.weight,
                })
                .collect()
        };

        Self {
            spawn_range: data.spawn_range,
            total_mobs: data.total_mobs,
            simultaneous_mobs: data.simultaneous_mobs,
            total_mobs_added_per_player: data.total_mobs_added_per_player,
            simultaneous_mobs_added_per_player: data.simultaneous_mobs_added_per_player,
            ticks_between_spawn: data.ticks_between_spawn,
            spawn_potentials,
            loot_tables_to_eject,
            items_to_drop_when_ominous: data
                .items_to_drop_when_ominous
                .map_or(defaults.items_to_drop_when_ominous, ToString::to_string),
            source: None,
        }
    }
}

impl TrialSpawnerConfig {
    pub const DEFAULT_ITEMS_TO_DROP_WHEN_OMINOUS: &'static str =
        "minecraft:spawners/trial_chamber/items_to_drop_when_ominous";
    const DEFAULT_LOOT_TABLES_TO_EJECT: [&'static str; 2] = [
        "minecraft:spawners/trial_chamber/consumables",
        "minecraft:spawners/trial_chamber/key",
    ];
    pub const TICKS_BETWEEN_ITEM_SPAWNERS: i64 = 160;

    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::from_registry(key).or_else(|| Self::from_registry(&format!("{key}/normal")))
    }

    #[must_use]
    pub fn from_ominous_key(key: &str) -> Option<Self> {
        Self::from_registry(key).or_else(|| Self::from_registry(&format!("{key}/ominous")))
    }

    fn from_registry(key: &str) -> Option<Self> {
        let mut config = Self::from(pumpkin_data::trial_spawner::get_trial_spawner_config(key)?);
        // TODO: the generated configs lack the entity tags.
        for potential in &mut config.spawn_potentials {
            let entity = &mut Arc::make_mut(&mut potential.data).entity_to_spawn;
            if key.contains("small_melee/baby_zombie/") {
                entity.put_bool("IsBaby", true);
            } else if key.contains("small_melee/slime/") {
                entity.put_byte("Size", if potential.weight == 3 { 1 } else { 2 });
            }
        }
        let key = key.strip_prefix("minecraft:").unwrap_or(key);
        config.source = Some(NbtTag::String(format!("minecraft:{key}").into()));
        Some(config)
    }

    fn from_tag(tag: Option<&NbtTag>, from_key: impl Fn(&str) -> Option<Self>) -> Self {
        let Some(tag) = tag else {
            return Self::default();
        };
        let mut config = tag
            .extract_compound()
            .map(Self::from_nbt)
            .or_else(|| tag.extract_string().and_then(from_key))
            .unwrap_or_default();
        config.source = Some(tag.clone());
        config
    }

    /// `None` for the default config.
    fn to_tag(&self) -> Option<NbtTag> {
        self.source.clone().or_else(|| {
            (!self.spawn_potentials.is_empty()).then(|| {
                let mut nbt = NbtCompound::new();
                self.write_nbt(&mut nbt);
                NbtTag::Compound(nbt)
            })
        })
    }

    #[must_use]
    pub fn calculate_target_total_mobs(&self, additional_players: usize) -> i32 {
        let additional = additional_players as f32 * self.total_mobs_added_per_player;
        (self.total_mobs + additional).floor() as i32
    }

    #[must_use]
    pub fn calculate_target_simultaneous_mobs(&self, additional_players: usize) -> i32 {
        let additional = additional_players as f32 * self.simultaneous_mobs_added_per_player;
        (self.simultaneous_mobs + additional).floor() as i32
    }

    #[must_use]
    pub fn with_spawning(&self, entity_type: &'static EntityType) -> Self {
        let mut clone = self.clone();
        clone.spawn_potentials = vec![WeightedSpawnData {
            data: Arc::new(SpawnData::from_entity_type(entity_type)),
            weight: 1,
        }];
        clone.source = None;
        clone
    }

    #[must_use]
    pub fn pick_spawn_data(&self) -> Option<Arc<SpawnData>> {
        pick_weighted(&self.spawn_potentials, |entry| entry.weight).map(|entry| entry.data.clone())
    }

    #[must_use]
    pub fn pick_loot_table(&self) -> Option<String> {
        pick_weighted(&self.loot_tables_to_eject, |entry| entry.weight)
            .map(|entry| entry.data.clone())
    }

    #[must_use]
    pub fn from_nbt(nbt: &NbtCompound) -> Self {
        let mut cfg = Self::default();

        if let Some(v) = nbt.get_numeric_int("spawn_range") {
            cfg.spawn_range = v;
        }
        if let Some(v) = nbt.get_numeric_float("total_mobs") {
            cfg.total_mobs = v;
        }
        if let Some(v) = nbt.get_numeric_float("simultaneous_mobs") {
            cfg.simultaneous_mobs = v;
        }
        if let Some(v) = nbt.get_numeric_float("total_mobs_added_per_player") {
            cfg.total_mobs_added_per_player = v;
        }
        if let Some(v) = nbt.get_numeric_float("simultaneous_mobs_added_per_player") {
            cfg.simultaneous_mobs_added_per_player = v;
        }
        if let Some(v) = nbt.get_numeric_int("ticks_between_spawn") {
            cfg.ticks_between_spawn = v;
        }
        if let Some(list) = nbt.get_list("spawn_potentials") {
            cfg.spawn_potentials = WeightedSpawnData::list_from_nbt(list);
        }

        if let Some(list) = nbt.get_list("loot_tables_to_eject") {
            cfg.loot_tables_to_eject = list
                .iter()
                .filter_map(|tag| {
                    let compound = tag.extract_compound()?;
                    let data = compound.get_string("data")?.to_string();
                    let weight = compound.get_numeric_int("weight").unwrap_or(1);
                    Some(WeightedLootTable { data, weight })
                })
                .collect();
        }

        if let Some(drop) = nbt.get_string("items_to_drop_when_ominous") {
            cfg.items_to_drop_when_ominous = drop.to_string();
        }

        cfg
    }

    pub fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_int("spawn_range", self.spawn_range);
        nbt.put_float("total_mobs", self.total_mobs);
        nbt.put_float("simultaneous_mobs", self.simultaneous_mobs);
        nbt.put_float(
            "total_mobs_added_per_player",
            self.total_mobs_added_per_player,
        );
        nbt.put_float(
            "simultaneous_mobs_added_per_player",
            self.simultaneous_mobs_added_per_player,
        );
        nbt.put_int("ticks_between_spawn", self.ticks_between_spawn);

        nbt.put(
            "spawn_potentials",
            WeightedSpawnData::list_to_nbt(&self.spawn_potentials),
        );
        let loot_tables = self
            .loot_tables_to_eject
            .iter()
            .map(|loot| {
                let mut entry = NbtCompound::new();
                entry.put_string("data", loot.data.clone());
                entry.put_int("weight", loot.weight);
                NbtTag::Compound(entry)
            })
            .collect();
        nbt.put("loot_tables_to_eject", NbtTag::List(loot_tables));
        nbt.put_string(
            "items_to_drop_when_ominous",
            self.items_to_drop_when_ominous.clone(),
        );
    }
}

/// Combined normal and ominous configuration with shared range and cooldown parameters.
#[derive(Clone, Debug)]
pub struct TrialSpawnerFullConfig {
    pub normal: TrialSpawnerConfig,
    pub ominous: TrialSpawnerConfig,
    pub target_cooldown_length: i64,
    pub required_player_range: i32,
}

impl Default for TrialSpawnerFullConfig {
    fn default() -> Self {
        Self {
            normal: TrialSpawnerConfig::default(),
            ominous: TrialSpawnerConfig::default(),
            target_cooldown_length: 36000,
            required_player_range: 14,
        }
    }
}

impl TrialSpawnerFullConfig {
    #[must_use]
    pub fn from_key(key: &pumpkin_data::trial_spawner::TrialSpawnerKey) -> Self {
        Self {
            normal: TrialSpawnerConfig::from_key(key.name()).unwrap_or_default(),
            ominous: TrialSpawnerConfig::from_ominous_key(key.name()).unwrap_or_default(),
            target_cooldown_length: 36000,
            required_player_range: 14,
        }
    }

    #[must_use]
    pub fn override_entity(&self, entity_type: &'static EntityType) -> Self {
        Self {
            normal: self.normal.with_spawning(entity_type),
            ominous: self.ominous.with_spawning(entity_type),
            target_cooldown_length: self.target_cooldown_length,
            required_player_range: self.required_player_range,
        }
    }

    #[must_use]
    pub fn from_nbt(nbt: &NbtCompound) -> Self {
        if let Some(key_str) = nbt.get_string("key").or_else(|| nbt.get_string("config"))
            && let Some(trial_key) = TrialSpawnerKey::from_name(key_str)
        {
            return Self::from_key(&trial_key);
        }

        let normal =
            TrialSpawnerConfig::from_tag(nbt.get("normal_config"), TrialSpawnerConfig::from_key);
        let ominous = TrialSpawnerConfig::from_tag(
            nbt.get("ominous_config"),
            TrialSpawnerConfig::from_ominous_key,
        );
        let target_cooldown_length = nbt
            .get_numeric_int("target_cooldown_length")
            .map_or(TrialSpawner::DEFAULT_TARGET_COOLDOWN_LENGTH, i64::from);
        let required_player_range = nbt
            .get_numeric_int("required_player_range")
            .unwrap_or(TrialSpawner::DEFAULT_PLAYER_SCAN_RANGE);

        Self {
            normal,
            ominous,
            target_cooldown_length,
            required_player_range,
        }
    }

    pub fn write_nbt(&self, nbt: &mut NbtCompound) {
        if let Some(normal) = self.normal.to_tag() {
            nbt.put("normal_config", normal);
        }
        if let Some(ominous) = self.ominous.to_tag() {
            nbt.put("ominous_config", ominous);
        }
        if self.target_cooldown_length != TrialSpawner::DEFAULT_TARGET_COOLDOWN_LENGTH {
            nbt.put_int("target_cooldown_length", self.target_cooldown_length as i32);
        }
        if self.required_player_range != TrialSpawner::DEFAULT_PLAYER_SCAN_RANGE {
            nbt.put_int("required_player_range", self.required_player_range);
        }
    }
}

#[derive(Clone, Default)]
struct DispensingCache(Option<Vec<(ItemStack, i32)>>);

impl std::fmt::Debug for DispensingCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("DispensingCache")
            .field(&self.0.as_ref().map(Vec::len))
            .finish()
    }
}

/// Dynamic state data tracking current progress of a trial spawner.
#[derive(Clone, Debug, Default)]
pub struct TrialSpawnerStateData {
    /// Vanilla `detectedPlayers` / `currentMobs` are `java.util.HashSet<UUID>`: the ominous reset
    /// walks the mobs (drops and particles) in that order, and it is the saved list order.
    pub registered_players: pumpkin_util::java_hash::JavaHashSet<Uuid>,
    pub current_mobs: pumpkin_util::java_hash::JavaHashSet<Uuid>,
    pub cooldown_ends_at: i64,
    pub next_mob_spawns_at: i64,
    pub total_mobs_spawned: i32,
    pub next_spawn_data: Option<Arc<SpawnData>>,
    pub ejecting_loot_table: Option<String>,
    dispensing: DispensingCache,
}

impl TrialSpawnerStateData {
    pub fn reset(&mut self) {
        self.current_mobs.clear();
        self.next_spawn_data = None;
        self.reset_statistics();
    }

    pub fn reset_statistics(&mut self) {
        self.registered_players.clear();
        self.total_mobs_spawned = 0;
        self.next_mob_spawns_at = 0;
        self.cooldown_ends_at = 0;
    }

    const fn is_ready_to_open_shutter(&self, game_time: i64, target_cooldown_length: i64) -> bool {
        let cooldown_started_at = self.cooldown_ends_at.wrapping_sub(target_cooldown_length);
        game_time as f32
            >= cooldown_started_at as f32 + TrialSpawner::DELAY_BEFORE_EJECT_AFTER_KILLING_LAST_MOB
    }

    const fn is_ready_to_eject_items(&self, game_time: i64, target_cooldown_length: i64) -> bool {
        let cooldown_started_at = self.cooldown_ends_at.wrapping_sub(target_cooldown_length);
        game_time.wrapping_sub(cooldown_started_at) % TrialSpawner::TIME_BETWEEN_EACH_EJECTION == 0
    }

    pub fn get_dispensing_items(
        &mut self,
        world: &Arc<World>,
        config: &TrialSpawnerConfig,
        pos: BlockPos,
    ) -> &[(ItemStack, i32)] {
        if self.dispensing.0.is_none() {
            let key = &config.items_to_drop_when_ominous;
            let mut entries = Vec::new();
            if let Some(loot_table) = world.get_loot_table(key) {
                let low_res = BlockPos::new(
                    (pos.0.x as f32 / 30.0).floor() as i32,
                    (pos.0.y as f32 / 20.0).floor() as i32,
                    (pos.0.z as f32 / 30.0).floor() as i32,
                );
                let seed = (world.level.seed.0 as i64).wrapping_add(low_res.as_long());
                let drops = loot_table.generate_loot_with_context(
                    seed,
                    &crate::world::loot::LootContextParameters {
                        world: Some(world),
                        ..Default::default()
                    },
                );
                for drop in drops {
                    if !drop.is_empty() {
                        let weight = i32::from(drop.item_count).max(1);
                        entries.push((drop.copy_with_count(1), weight));
                    }
                }
            }
            self.dispensing.0 = Some(entries);
        }
        self.dispensing.0.as_deref().unwrap_or(&[])
    }

    #[must_use]
    pub fn from_nbt(nbt: &NbtCompound) -> Self {
        let mut data = Self {
            registered_players: uuids_from_nbt(nbt, "registered_players").collect(),
            current_mobs: uuids_from_nbt(nbt, "current_mobs").collect(),
            ..Self::default()
        };

        if let Some(v) = nbt
            .get_long("cooldown_ends_at")
            .or_else(|| nbt.get_int("cooldown_ends_at").map(i64::from))
        {
            data.cooldown_ends_at = v;
        }

        if let Some(v) = nbt
            .get_long("next_mob_spawns_at")
            .or_else(|| nbt.get_int("next_mob_spawns_at").map(i64::from))
        {
            data.next_mob_spawns_at = v;
        }

        if let Some(v) = nbt.get_numeric_int("total_mobs_spawned") {
            data.total_mobs_spawned = v;
        }

        if let Some(spawn_data_cmp) = nbt.get_compound("spawn_data") {
            data.next_spawn_data = Some(Arc::new(SpawnData::from_nbt(spawn_data_cmp)));
        }

        if let Some(loot) = nbt.get_string("ejecting_loot_table") {
            data.ejecting_loot_table = Some(loot.to_string());
        }

        data
    }

    pub fn write_nbt(&self, nbt: &mut NbtCompound) {
        if !self.registered_players.is_empty() {
            nbt.put(
                "registered_players",
                uuids_to_nbt(self.registered_players.iter()),
            );
        }
        if !self.current_mobs.is_empty() {
            nbt.put("current_mobs", uuids_to_nbt(self.current_mobs.iter()));
        }
        if self.cooldown_ends_at != 0 {
            nbt.put_long("cooldown_ends_at", self.cooldown_ends_at);
        }
        if self.next_mob_spawns_at != 0 {
            nbt.put_long("next_mob_spawns_at", self.next_mob_spawns_at);
        }
        if self.total_mobs_spawned != 0 {
            nbt.put_int("total_mobs_spawned", self.total_mobs_spawned);
        }

        self.write_spawn_data(nbt);

        if let Some(loot) = &self.ejecting_loot_table {
            nbt.put_string("ejecting_loot_table", loot.clone());
        }
    }

    fn write_spawn_data(&self, nbt: &mut NbtCompound) {
        if let Some(spawn_data) = &self.next_spawn_data {
            nbt.put_compound("spawn_data", spawn_data.to_nbt());
        }
    }
}

/// Core Trial Spawner engine and state machine logic.
#[derive(Clone, Default)]
pub struct TrialSpawner {
    pub data: TrialSpawnerStateData,
    pub config: Arc<TrialSpawnerFullConfig>,
    pub player_detector: PlayerDetector,
    pub override_peaceful_and_mob_spawn_rule: bool,
    pub is_ominous: bool,
    /// The clients have to be told what spins in the spawner.
    updated: bool,
}

impl TrialSpawner {
    pub const DETECT_PLAYER_SPAWN_BUFFER: i64 = 40;
    pub const DEFAULT_TARGET_COOLDOWN_LENGTH: i64 = 36000;
    pub const DEFAULT_PLAYER_SCAN_RANGE: i32 = 14;
    pub const MAX_MOB_TRACKING_DISTANCE_SQR: f64 = 47.0 * 47.0;
    const DELAY_BETWEEN_PLAYER_SCANS: i64 = 20;
    const DELAY_BEFORE_EJECT_AFTER_KILLING_LAST_MOB: f32 = 40.0;
    const TIME_BETWEEN_EACH_EJECTION: i64 = 30;

    #[must_use]
    pub fn new(config: TrialSpawnerFullConfig, player_detector: PlayerDetector) -> Self {
        Self {
            data: TrialSpawnerStateData::default(),
            config: Arc::new(config),
            player_detector,
            override_peaceful_and_mob_spawn_rule: false,
            is_ominous: false,
            updated: false,
        }
    }

    #[must_use]
    pub fn active_config(&self) -> &TrialSpawnerConfig {
        if self.is_ominous {
            &self.config.ominous
        } else {
            &self.config.normal
        }
    }

    #[must_use]
    pub fn normal_config(&self) -> &TrialSpawnerConfig {
        &self.config.normal
    }

    #[must_use]
    pub fn ominous_config(&self) -> &TrialSpawnerConfig {
        &self.config.ominous
    }

    pub fn load(&mut self, nbt: &NbtCompound) {
        if let Some(spawner_data_cmp) = nbt.get_compound("spawner_data") {
            self.data = TrialSpawnerStateData::from_nbt(spawner_data_cmp);
        } else {
            self.data = TrialSpawnerStateData::from_nbt(nbt);
        }
        self.config = Arc::new(TrialSpawnerFullConfig::from_nbt(nbt));
    }

    pub fn store(&self, nbt: &mut NbtCompound) {
        self.config.write_nbt(nbt);
        self.data.write_nbt(nbt);
    }

    /// The game time of the spawner's clock domain: its region's time in region scope (S10),
    /// the world's age otherwise (`query_gametime`, as before).
    pub(super) fn game_time(world: &World) -> i64 {
        world.get_world_age()
    }

    fn has_mob_to_spawn(&mut self) -> bool {
        self.get_or_create_next_spawn_data().has_entity_id()
            || !self.active_config().spawn_potentials.is_empty()
    }

    fn get_or_create_next_spawn_data(&mut self) -> Arc<SpawnData> {
        if let Some(data) = &self.data.next_spawn_data {
            return data.clone();
        }
        let data = self.active_config().pick_spawn_data().unwrap_or_default();
        self.data.next_spawn_data = Some(data.clone());
        self.updated = true;
        data
    }

    pub fn apply_ominous(&mut self, world: &Arc<World>, spawner_pos: BlockPos) {
        self.set_ominous(world, spawner_pos, true);
        world.sync_world_event(
            WorldEvent::ParticlesTrialSpawnerBecomeOminous,
            spawner_pos,
            1,
        );
        self.is_ominous = true;
        self.reset_after_becoming_ominous(world);
    }

    fn reset_after_becoming_ominous(&mut self, world: &Arc<World>) {
        for id in std::mem::take(&mut self.data.current_mobs) {
            if let Some(entity) = world.get_entity_by_uuid(id) {
                world.sync_world_event(
                    WorldEvent::ParticlesTrialSpawnerSpawnMobAt,
                    entity.get_entity().block_pos.load(),
                    TrialSpawnerFlameParticle::Normal.encode(),
                );
                if let Some(mob) = entity.get_mob() {
                    mob.get_mob_entity().drop_preserved_equipment();
                }
                // Paper TrialSpawnerStateData.resetAfterBecomingOminous
                // (TrialSpawnerStateData.java:188): DESPAWN.
                entity
                    .get_entity()
                    .fire_remove_event(crate::entity::EntityRemoveCause::Despawn);
                world.remove_entity(entity.as_ref());
            }
        }

        let game_time = Self::game_time(world);
        if !self.config.ominous.spawn_potentials.is_empty() {
            self.data.next_spawn_data = None;
        }
        self.data.total_mobs_spawned = 0;
        self.data.next_mob_spawns_at =
            game_time + i64::from(self.config.ominous.ticks_between_spawn);
        self.updated = true;
        self.data.cooldown_ends_at = game_time + TrialSpawnerConfig::TICKS_BETWEEN_ITEM_SPAWNERS;
    }

    /// The first player with trial omen, or else the last one with bad omen.
    fn find_player_with_ominous_effect(
        world: &World,
        players: &[Uuid],
    ) -> Option<(Arc<Player>, &'static StatusEffect)> {
        let mut with_bad_omen = None;
        for player in players
            .iter()
            .filter_map(|uuid| world.get_player_by_uuid(*uuid))
        {
            if player.has_effect(&StatusEffect::TRIAL_OMEN) {
                return Some((player, &StatusEffect::TRIAL_OMEN));
            }
            if player.has_effect(&StatusEffect::BAD_OMEN) {
                with_bad_omen = Some((player, &StatusEffect::BAD_OMEN));
            }
        }
        with_bad_omen
    }

    fn transform_bad_omen_into_trial_omen(player: &Player) {
        if let Some(bad_omen) = player.get_effect(&StatusEffect::BAD_OMEN) {
            let amplifier = i32::from(bad_omen.amplifier) + 1;
            player.remove_effect(&StatusEffect::BAD_OMEN);
            player.add_effect(Effect {
                effect_type: &StatusEffect::TRIAL_OMEN,
                duration: 18000 * amplifier,
                amplifier: 0,
                ambient: false,
                show_particles: true,
                show_icon: true,
                blend: true,
            });
        }
    }

    /// Vanilla `TrialSpawnerStateData.tryDetectPlayers`.
    fn try_detect_players(
        &mut self,
        world: &Arc<World>,
        spawner_pos: BlockPos,
        state: TrialSpawnerState,
    ) {
        let game_time = Self::game_time(world);
        let in_cooldown = state == TrialSpawnerState::Cooldown;
        if spawner_pos.as_long().wrapping_add(game_time) % Self::DELAY_BETWEEN_PLAYER_SCANS != 0
            || in_cooldown && self.is_ominous
        {
            return;
        }
        let range = f64::from(self.config.required_player_range);
        let in_line_of_sight = self.player_detector.detect(world, spawner_pos, range, true);

        let became_ominous = if !self.is_ominous
            && let Some((player, effect)) =
                Self::find_player_with_ominous_effect(world, &in_line_of_sight)
        {
            if effect == &StatusEffect::BAD_OMEN {
                Self::transform_bad_omen_into_trial_omen(&player);
            }
            world.sync_world_event(
                WorldEvent::ParticlesTrialSpawnerBecomeOminous,
                BlockPos::floored_v(player.eye_position()),
                0,
            );
            self.apply_ominous(world, spawner_pos);
            true
        } else {
            false
        };

        if in_cooldown && !became_ominous {
            return;
        }
        let found = if self.data.registered_players.is_empty() {
            in_line_of_sight
        } else {
            self.player_detector
                .detect(world, spawner_pos, range, false)
        };
        let known = self.data.registered_players.len();
        self.data.registered_players.extend(found);
        if self.data.registered_players.len() == known {
            return;
        }
        self.data.next_mob_spawns_at =
            (game_time + Self::DETECT_PLAYER_SPAWN_BUFFER).max(self.data.next_mob_spawns_at);
        if !became_ominous {
            let event = if self.is_ominous {
                WorldEvent::ParticlesTrialSpawnerDetectPlayerOminous
            } else {
                WorldEvent::ParticlesTrialSpawnerDetectPlayer
            };
            world.sync_world_event(
                event,
                spawner_pos,
                self.data.registered_players.len() as i32,
            );
        }
    }

    pub fn remove_ominous(&mut self, world: &Arc<World>, spawner_pos: BlockPos) {
        self.set_ominous(world, spawner_pos, false);
        self.is_ominous = false;
    }

    #[must_use]
    pub const fn is_ominous(&self) -> bool {
        self.is_ominous
    }

    #[must_use]
    pub fn target_cooldown_length(&self) -> i64 {
        self.config.target_cooldown_length
    }

    #[must_use]
    pub fn required_player_range(&self) -> i32 {
        self.config.required_player_range
    }

    pub fn get_state(&self, world: &World, spawner_pos: BlockPos) -> TrialSpawnerState {
        let block_id = world.get_block_state_id(&spawner_pos);
        let block = world.get_block(&spawner_pos);
        if block.id == pumpkin_data::BlockId::TRIAL_SPAWNER {
            TrialSpawnerLikeProperties::from_state_id(block_id).trial_spawner_state
        } else {
            TrialSpawnerState::Inactive
        }
    }

    pub fn set_state(&self, world: &Arc<World>, spawner_pos: BlockPos, state: TrialSpawnerState) {
        let block_id = world.get_block_state_id(&spawner_pos);
        let block = world.get_block(&spawner_pos);
        if block.id == pumpkin_data::BlockId::TRIAL_SPAWNER {
            let mut props = TrialSpawnerLikeProperties::from_state_id(block_id);
            if props.trial_spawner_state != state {
                props.trial_spawner_state = state;
                world.set_block_state(
                    &spawner_pos,
                    props.to_state_id(block),
                    pumpkin_world::world::BlockFlags::NOTIFY_ALL,
                );
            }
        }
    }

    pub fn set_ominous(&self, world: &Arc<World>, spawner_pos: BlockPos, ominous: bool) {
        let block_id = world.get_block_state_id(&spawner_pos);
        let block = world.get_block(&spawner_pos);
        if block.id == pumpkin_data::BlockId::TRIAL_SPAWNER {
            let mut props = TrialSpawnerLikeProperties::from_state_id(block_id);
            if props.ominous != ominous {
                props.ominous = ominous;
                world.set_block_state(
                    &spawner_pos,
                    props.to_state_id(block),
                    pumpkin_world::world::BlockFlags::NOTIFY_ALL,
                );
            }
        }
    }

    #[must_use]
    pub fn can_spawn_in_level(&self, world: &World) -> bool {
        let level_info = world.level_info.load();
        if !level_info.game_rules.spawner_blocks_work {
            return false;
        }
        if self.override_peaceful_and_mob_spawn_rule {
            return true;
        }
        if level_info.difficulty == Difficulty::Peaceful {
            return false;
        }
        level_info.game_rules.spawn_mobs
    }

    pub fn spawn_mob(&mut self, world: &Arc<World>, spawner_pos: BlockPos) -> Option<Uuid> {
        let spawn_data = self.get_or_create_next_spawn_data();
        let entity_type = spawn_data.entity_type()?;
        let spawn_pos = spawn_data.spawn_pos(spawner_pos, self.active_config().spawn_range);
        let spawn_block_pos = BlockPos::floored_v(spawn_pos);
        if !world.is_space_empty(entity_type.get_spawn_bounding_box(
            spawn_pos.x,
            spawn_pos.y,
            spawn_pos.z,
        )) || !in_line_of_sight(world, spawner_pos.to_centered_f64(), spawn_pos)
            || !check_spawn_rules(
                entity_type,
                world.as_ref(),
                &spawn_block_pos,
                world.is_thundering(),
                EntitySpawnReason::TrialSpawner,
            )
            || spawn_data.custom_rules_allow(world, &spawn_block_pos) == Some(false)
        {
            return None;
        }

        let entity = spawn_data.create_entity(entity_type, spawn_pos, world);
        if let Some(mob) = entity.get_mob() {
            if !mob.check_spawn_obstruction(world.as_ref()) {
                return None;
            }
            spawn_data.finalize(&entity, world, EntitySpawnReason::TrialSpawner);
            mob.get_mob_entity().set_persistence_required();
            spawn_data.equip(&entity, world);
        }

        if world.with_unplaced_entity(&entity, || {
            world.cancelled_by_plugin(|| {
                crate::plugin::api::events::entity::trial_spawner_spawn::TrialSpawnerSpawnEvent::new(
                    entity.get_entity().entity_id,
                    spawner_pos,
                )
            })
        }) || !add_spawned_entity(&entity, world, crate::world::CreatureSpawnReason::TrialSpawner)
        {
            return None;
        }

        let flame = if self.is_ominous {
            TrialSpawnerFlameParticle::Ominous
        } else {
            TrialSpawnerFlameParticle::Normal
        };
        world.sync_world_event(
            WorldEvent::ParticlesTrialSpawnerSpawn,
            spawner_pos,
            flame.encode(),
        );
        world.sync_world_event(
            WorldEvent::ParticlesTrialSpawnerSpawnMobAt,
            spawn_block_pos,
            flame.encode(),
        );
        Some(entity.get_entity().entity_uuid)
    }

    fn spawn_ominous_item_spawner(
        &mut self,
        world: &Arc<World>,
        spawner_pos: BlockPos,
        game_time: i64,
    ) {
        let config = self.active_config().clone();
        let dispensing = self.data.get_dispensing_items(world, &config, spawner_pos);
        let total_weight: i32 = dispensing.iter().map(|(_, w)| *w).sum();
        if total_weight <= 0 {
            return;
        }

        let mut rng = rand::rng();
        let mut roll = rng.random_range(0..total_weight);
        let mut chosen = None;
        for (stack, weight) in dispensing {
            if roll < *weight {
                chosen = Some(stack.clone());
                break;
            }
            roll -= *weight;
        }
        let Some(item_to_dispense) = chosen.filter(|s| !s.is_empty()) else {
            return;
        };

        if game_time < self.data.cooldown_ends_at {
            return;
        }

        let Some(pos) = self.calculate_position_to_spawn_spawner(world, spawner_pos) else {
            return;
        };

        let item_spawner = crate::entity::ominous_item_spawner::OminousItemSpawnerEntity::create(
            world.clone(),
            pos,
            item_to_dispense,
        );
        world.spawn_entity(item_spawner);

        let pitch = (rng.random::<f32>() - rng.random::<f32>()).mul_add(0.2, 1.0);
        let sound_pos = BlockPos::floored_v(pos).to_centered_f64();
        world.play_sound_fine(
            Sound::BlockTrialSpawnerSpawnItemBegin,
            SoundCategory::Blocks,
            &sound_pos,
            1.0,
            pitch,
        );
        self.data.cooldown_ends_at = game_time + TrialSpawnerConfig::TICKS_BETWEEN_ITEM_SPAWNERS;
    }

    fn calculate_position_to_spawn_spawner(
        &self,
        world: &Arc<World>,
        spawner_pos: BlockPos,
    ) -> Option<Vector3<f64>> {
        let center = spawner_pos.to_centered_f64();
        let max_dist_sq = f64::from(self.config.required_player_range).powi(2);

        let nearby_players: Vec<(Vector3<f64>, f32)> = self
            .data
            .registered_players
            .iter()
            .filter_map(|&uuid| {
                let player = world.get_player_by_uuid(uuid)?;
                let mode = player.gamemode.load();
                if mode == pumpkin_util::GameMode::Creative
                    || mode == pumpkin_util::GameMode::Spectator
                {
                    return None;
                }
                let ent = player.get_entity();
                let pos = ent.pos.load();
                (ent.is_alive() && pos.squared_distance_to_vec(&center) <= max_dist_sq)
                    .then_some((pos, ent.height()))
            })
            .collect();
        if nearby_players.is_empty() {
            return None;
        }

        let nearby_mobs: Vec<(Vector3<f64>, f32)> = self
            .data
            .current_mobs
            .iter()
            .filter_map(|&uuid| {
                let entity = world.get_entity_by_uuid(uuid)?;
                let ent = entity.get_entity();
                let pos = ent.pos.load();
                (ent.is_alive() && pos.squared_distance_to_vec(&center) <= max_dist_sq)
                    .then_some((pos, ent.height()))
            })
            .collect();

        let mut rng = rand::rng();
        let eligible = if rng.random_bool(0.5) {
            &nearby_mobs
        } else {
            &nearby_players
        };
        if eligible.is_empty() {
            return None;
        }
        let (entity_pos, entity_height) = if eligible.len() == 1 {
            eligible[0]
        } else {
            eligible[rng.random_range(0..eligible.len())]
        };

        let try_spawn_pos = Vector3::new(
            entity_pos.x,
            entity_pos.y + f64::from(entity_height) + 2.0 + f64::from(rng.random_range(0..4)),
            entity_pos.z,
        );
        let hit = world.clip(&pumpkin_world::clip::ClipContext::new(
            entity_pos,
            try_spawn_pos,
            pumpkin_world::clip::ClipBlock::Visual,
            pumpkin_world::clip::ClipFluid::None,
        ));
        let down = hit
            .block_pos
            .to_centered_f64()
            .sub(&Vector3::new(0.0, 1.0, 0.0));
        let block_pos_down = BlockPos::floored_v(down);
        world
            .get_block_state(&block_pos_down)
            .collision_shapes
            .is_empty()
            .then_some(down)
    }

    pub fn eject_reward(world: &Arc<World>, spawner_pos: BlockPos, ejecting_loot_table: &str) {
        let Some(loot_table) = world.get_loot_table(ejecting_loot_table) else {
            return;
        };
        let mut items = loot_table.generate_loot_with_context(
            rand::random(),
            &crate::world::loot::LootContextParameters {
                world: Some(world),
                ..Default::default()
            },
        );
        if items.is_empty() {
            return;
        }
        if let Some(event) = world.plugin_event(|| BlockDispenseLootEvent {
            block_pos: spawner_pos,
            world: world.clone(),
            items: items.clone(),
            player: None,
            loot_table: ejecting_loot_table.to_string(),
            cancelled: false,
        }) {
            if event.cancelled {
                return;
            }
            items = event.items;
        }
        for stack in items {
            eject_upwards(world, spawner_pos, stack);
        }
        world.sync_world_event(WorldEvent::AnimationTrialSpawnerEjectItem, spawner_pos, 0);
    }

    pub fn tick_server(&mut self, world: &Arc<World>, spawner_pos: BlockPos, is_ominous: bool) {
        self.is_ominous = is_ominous;
        let current_state = self.get_state(world, spawner_pos);

        let tracked = self.data.current_mobs.len();
        self.data.current_mobs.retain(|id| {
            world.get_entity_by_uuid(*id).is_some_and(|entity| {
                let entity = entity.get_entity();
                entity.is_alive()
                    && block_distance_squared(entity.block_pos.load(), spawner_pos)
                        <= Self::MAX_MOB_TRACKING_DISTANCE_SQR
            })
        });
        if self.data.current_mobs.len() != tracked {
            self.data.next_mob_spawns_at =
                Self::game_time(world) + i64::from(self.active_config().ticks_between_spawn);
        }

        let next_state = self.tick_and_get_next(world, spawner_pos, current_state);
        if next_state != current_state {
            self.set_state(world, spawner_pos, next_state);
        }
    }

    /// Vanilla `TrialSpawnerState.tickAndGetNext`.
    fn tick_and_get_next(
        &mut self,
        world: &Arc<World>,
        spawner_pos: BlockPos,
        current_state: TrialSpawnerState,
    ) -> TrialSpawnerState {
        let game_time = Self::game_time(world);
        let target_cooldown_length = self.config.target_cooldown_length;

        match current_state {
            TrialSpawnerState::Inactive => {
                let data = self.get_or_create_next_spawn_data();
                if data.entity_type().is_some() {
                    TrialSpawnerState::WaitingForPlayers
                } else {
                    TrialSpawnerState::Inactive
                }
            }
            TrialSpawnerState::WaitingForPlayers => {
                if !self.can_spawn_in_level(world) {
                    self.data.reset_statistics();
                    return TrialSpawnerState::WaitingForPlayers;
                }
                if !self.has_mob_to_spawn() {
                    return TrialSpawnerState::Inactive;
                }
                self.try_detect_players(world, spawner_pos, current_state);
                if self.data.registered_players.is_empty() {
                    TrialSpawnerState::WaitingForPlayers
                } else {
                    TrialSpawnerState::Active
                }
            }
            TrialSpawnerState::Active => self.tick_active(world, spawner_pos, game_time),
            TrialSpawnerState::WaitingForRewardEjection => {
                if self
                    .data
                    .is_ready_to_open_shutter(game_time, target_cooldown_length)
                {
                    Self::play_sound(world, spawner_pos, Sound::BlockTrialSpawnerOpenShutter);
                    TrialSpawnerState::EjectingReward
                } else {
                    TrialSpawnerState::WaitingForRewardEjection
                }
            }
            TrialSpawnerState::EjectingReward => {
                if !self
                    .data
                    .is_ready_to_eject_items(game_time, target_cooldown_length)
                {
                    return TrialSpawnerState::EjectingReward;
                }
                let Some(player) = self.data.registered_players.iter().next().copied() else {
                    Self::play_sound(world, spawner_pos, Sound::BlockTrialSpawnerCloseShutter);
                    self.data.ejecting_loot_table = None;
                    return TrialSpawnerState::Cooldown;
                };
                if self.data.ejecting_loot_table.is_none() {
                    self.data.ejecting_loot_table = self.active_config().pick_loot_table();
                }
                if let Some(loot_table) = &self.data.ejecting_loot_table {
                    Self::eject_reward(world, spawner_pos, loot_table);
                }
                self.data.registered_players.remove(&player);
                TrialSpawnerState::EjectingReward
            }
            TrialSpawnerState::Cooldown => {
                self.try_detect_players(world, spawner_pos, current_state);
                if !self.data.registered_players.is_empty() {
                    self.data.total_mobs_spawned = 0;
                    self.data.next_mob_spawns_at = 0;
                    TrialSpawnerState::Active
                } else if game_time >= self.data.cooldown_ends_at {
                    self.remove_ominous(world, spawner_pos);
                    self.data.reset();
                    TrialSpawnerState::WaitingForPlayers
                } else {
                    TrialSpawnerState::Cooldown
                }
            }
        }
    }

    fn tick_active(
        &mut self,
        world: &Arc<World>,
        spawner_pos: BlockPos,
        game_time: i64,
    ) -> TrialSpawnerState {
        if !self.can_spawn_in_level(world) {
            self.data.reset_statistics();
            return TrialSpawnerState::WaitingForPlayers;
        }
        if !self.has_mob_to_spawn() {
            return TrialSpawnerState::Inactive;
        }

        // Vanilla takes the config and the player count before it looks for players.
        let was_ominous = self.is_ominous;
        let additional_players = self.data.registered_players.len().saturating_sub(1);
        self.try_detect_players(world, spawner_pos, TrialSpawnerState::Active);
        if self.is_ominous {
            self.spawn_ominous_item_spawner(world, spawner_pos, game_time);
        }

        let full_config = self.config.clone();
        let config = if was_ominous {
            &full_config.ominous
        } else {
            &full_config.normal
        };
        if self.data.total_mobs_spawned >= config.calculate_target_total_mobs(additional_players) {
            if self.data.current_mobs.is_empty() {
                self.data.cooldown_ends_at = game_time + full_config.target_cooldown_length;
                self.data.total_mobs_spawned = 0;
                self.data.next_mob_spawns_at = 0;
                return TrialSpawnerState::WaitingForRewardEjection;
            }
        } else if game_time >= self.data.next_mob_spawns_at
            && (self.data.current_mobs.len() as i32)
                < config.calculate_target_simultaneous_mobs(additional_players)
            && let Some(uuid) = self.spawn_mob(world, spawner_pos)
        {
            self.data.current_mobs.insert(uuid);
            self.data.total_mobs_spawned += 1;
            self.data.next_mob_spawns_at = game_time + i64::from(config.ticks_between_spawn);
            if let Some(next) = config.pick_spawn_data() {
                self.data.next_spawn_data = Some(next);
                self.updated = true;
            }
        }
        TrialSpawnerState::Active
    }

    fn play_sound(world: &Arc<World>, spawner_pos: BlockPos, sound: Sound) {
        world.play_sound(sound, SoundCategory::Blocks, &spawner_pos.to_centered_f64());
    }

    pub const fn set_player_detector(&mut self, player_detector: PlayerDetector) {
        self.player_detector = player_detector;
    }

    pub const fn override_peaceful_and_mob_spawn_rule(&mut self) {
        self.override_peaceful_and_mob_spawn_rule = true;
    }
}

pub struct TrialSpawnerBlockEntity {
    pub position: BlockPos,
    pub trial_spawner: Mutex<TrialSpawner>,
}

impl BlockEntity for TrialSpawnerBlockEntity {
    fn shift_stamps(&self, delta: i64) {
        let mut spawner = self.lock();
        let data = &mut spawner.data;
        for stamp in [&mut data.cooldown_ends_at, &mut data.next_mob_spawns_at] {
            if *stamp != 0 {
                crate::server::regions::clock::shift_stamp(stamp, delta);
            }
        }
    }

    fn stamps_to_world(&self, nbt: &mut NbtCompound, lag: i64) {
        for key in ["cooldown_ends_at", "next_mob_spawns_at"] {
            crate::server::regions::clock::shift_saved_long(nbt, &[], key, lag, |t| t != 0);
        }
    }

    fn resource_location(&self) -> &'static str {
        Self::ID
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        let block_id = world.get_block_state_id(&self.position);
        let block = world.get_block(&self.position);
        let is_ominous = if block.id == pumpkin_data::BlockId::TRIAL_SPAWNER {
            TrialSpawnerLikeProperties::from_state_id(block_id).ominous
        } else {
            false
        };

        // Plugins are asked during the tick and may read or change this block entity.
        let mut spawner = self.lock().clone();
        spawner.tick_server(world, self.position, is_ominous);
        let updated = std::mem::take(&mut spawner.updated);
        let mut current = self.lock();
        if !Arc::ptr_eq(&current.config, &spawner.config) {
            return;
        }
        *current = spawner;
        drop(current);
        if updated && let Some(block_entity) = world.get_block_entity(&self.position) {
            world.update_block_entity(&block_entity);
        }
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let mut spawner = TrialSpawner::default();
        spawner.load(nbt);
        Self {
            position,
            trial_spawner: Mutex::new(spawner),
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.lock().store(nbt);
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let spawner = self.lock();
        let mut nbt = NbtCompound::new();
        // Vanilla leaves the time out unless the spawner is active, but it has passed then.
        nbt.put_long("next_mob_spawns_at", spawner.data.next_mob_spawns_at);
        spawner.data.write_spawn_data(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl TrialSpawnerBlockEntity {
    pub const ID: &'static str = "minecraft:trial_spawner";

    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            trial_spawner: Mutex::new(TrialSpawner::default()),
        }
    }

    #[must_use]
    pub fn with_config(position: BlockPos, config: TrialSpawnerFullConfig) -> Self {
        Self {
            position,
            trial_spawner: Mutex::new(TrialSpawner::new(config, PlayerDetector::default())),
        }
    }

    #[must_use]
    pub fn from_key(position: BlockPos, key: &TrialSpawnerKey) -> Self {
        Self::with_config(position, TrialSpawnerFullConfig::from_key(key))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TrialSpawner> {
        self.trial_spawner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Vanilla `TrialSpawner.overrideEntityToSpawn`.
    pub fn set_entity_type(&self, entity_type: &'static EntityType, world: &Arc<World>) {
        self.set_config(world, |config| config.override_entity(entity_type));
    }

    pub fn set_trial_spawner_key(&self, key: &TrialSpawnerKey, world: &Arc<World>) {
        self.set_config(world, |_| TrialSpawnerFullConfig::from_key(key));
    }

    fn set_config(
        &self,
        world: &Arc<World>,
        change: impl FnOnce(&TrialSpawnerFullConfig) -> TrialSpawnerFullConfig,
    ) {
        let spawner = {
            let mut spawner = self.lock();
            spawner.data.reset();
            spawner.config = Arc::new(change(&spawner.config));
            spawner.clone()
        };
        spawner.set_state(world, self.position, TrialSpawnerState::Inactive);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trial_spawner_config_scaling() {
        let config = TrialSpawnerConfig {
            total_mobs: 6.0,
            simultaneous_mobs: 2.0,
            total_mobs_added_per_player: 2.0,
            simultaneous_mobs_added_per_player: 1.0,
            ..Default::default()
        };

        assert_eq!(config.calculate_target_total_mobs(0), 6);
        assert_eq!(config.calculate_target_simultaneous_mobs(0), 2);
        assert_eq!(config.calculate_target_total_mobs(2), 10);
        assert_eq!(config.calculate_target_simultaneous_mobs(2), 4);
    }

    #[test]
    fn a_config_key_stays_a_key() {
        let mut nbt = NbtCompound::new();
        nbt.put_string(
            "normal_config",
            "minecraft:trial_chamber/small_melee/slime/normal".to_string(),
        );
        let mut spawner = TrialSpawner::default();
        spawner.load(&nbt);
        assert_eq!(spawner.config.normal.spawn_potentials.len(), 2);
        assert_eq!(spawner.config.normal.loot_tables_to_eject.len(), 2);
        assert_eq!(
            spawner.config.normal.spawn_potentials[0]
                .data
                .entity_to_spawn
                .get_byte("Size"),
            Some(1)
        );

        let mut saved = NbtCompound::new();
        spawner.store(&mut saved);
        assert_eq!(saved.get("normal_config"), nbt.get("normal_config"));
        assert!(!saved.has("spawn_data"));
    }

    #[test]
    fn trial_spawner_nbt_roundtrip() {
        let mut original = TrialSpawner::default();
        let test_uuid = Uuid::new_v4();
        original.data.registered_players.insert(test_uuid);
        original.data.total_mobs_spawned = 3;
        original.data.cooldown_ends_at = 12345;
        original.config = Arc::new(TrialSpawnerFullConfig {
            target_cooldown_length: 100,
            required_player_range: 5,
            ..Default::default()
        });

        let mut nbt = NbtCompound::new();
        original.store(&mut nbt);

        let mut loaded = TrialSpawner::default();
        loaded.load(&nbt);

        assert_eq!(loaded.data.total_mobs_spawned, 3);
        assert_eq!(loaded.data.cooldown_ends_at, 12345);
        assert_eq!(loaded.config.target_cooldown_length, 100);
        assert_eq!(loaded.config.required_player_range, 5);
        assert!(loaded.data.registered_players.contains(&test_uuid));
    }
}
