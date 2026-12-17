use crate::world::CreatureSpawnReason;
use std::{
    collections::HashSet,
    sync::{Arc, PoisonError},
};

use pumpkin_data::{
    data_component_impl::{EquipmentSlot, EquippableImpl},
    entity::EntityStatus,
    entity::EntityType,
    game_event::GameEvent,
};
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_protocol::bedrock::server::actor_event::ActorEventID;
use pumpkin_util::math::{position::BlockPos, vector3::Vector3};
use rand::RngExt;

use crate::{
    entity::{
        EntityBase,
        mob::{
            equipment::limit_for_slot,
            spawn::{EntitySpawnReason, finalize_spawn},
        },
        r#type::{load_entity, self_and_passengers},
    },
    world::{World, loot::LootContextParameters},
};

/// Vanilla `SpawnData`: what a spawner or trial spawner creates.
#[derive(Clone, Debug, Default)]
pub struct SpawnData {
    pub entity_to_spawn: NbtCompound,
    pub custom_spawn_rules: Option<NbtCompound>,
    pub equipment: Option<NbtCompound>,
}

impl SpawnData {
    #[must_use]
    pub fn from_entity_type(entity_type: &'static EntityType) -> Self {
        let mut data = Self::default();
        data.set_entity_type(entity_type);
        data
    }

    pub fn set_entity_type(&mut self, entity_type: &'static EntityType) {
        self.entity_to_spawn
            .put_string("id", format!("minecraft:{}", entity_type.resource_name));
    }

    #[must_use]
    pub fn from_nbt(nbt: &NbtCompound) -> Self {
        let entity_to_spawn = nbt.get_compound("entity").cloned().unwrap_or_else(|| {
            let mut entity = NbtCompound::new();
            if let Some(id) = nbt.get_string("id") {
                entity.put_string("id", id.to_string());
            }
            entity
        });
        Self {
            entity_to_spawn,
            custom_spawn_rules: nbt.get_compound("custom_spawn_rules").cloned(),
            equipment: nbt.get_compound("equipment").cloned(),
        }
    }

    #[must_use]
    pub fn to_nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        nbt.put_compound("entity", self.entity_to_spawn.clone());
        if let Some(rules) = &self.custom_spawn_rules {
            nbt.put_compound("custom_spawn_rules", rules.clone());
        }
        if let Some(equipment) = &self.equipment {
            nbt.put_compound("equipment", equipment.clone());
        }
        nbt
    }

    #[must_use]
    pub fn entity_type(&self) -> Option<&'static EntityType> {
        let id = self.entity_to_spawn.get_string("id")?;
        EntityType::from_name(id.strip_prefix("minecraft:").unwrap_or(id))
    }

    #[must_use]
    pub fn has_entity_id(&self) -> bool {
        self.entity_to_spawn.get_string("id").is_some()
    }

    /// The fixed position of the entity, or a random one around the spawner.
    pub(super) fn spawn_pos(&self, spawner_pos: BlockPos, spawn_range: i32) -> Vector3<f64> {
        if let Some([x, y, z]) = self.entity_to_spawn.get_list("Pos")
            && let (Some(x), Some(y), Some(z)) = (
                x.as_numeric_double(),
                y.as_numeric_double(),
                z.as_numeric_double(),
            )
        {
            return Vector3::new(x, y, z);
        }
        let mut rng = rand::rng();
        let mut horizontal = |axis: i32| {
            (rng.random::<f64>() - rng.random::<f64>())
                .mul_add(f64::from(spawn_range), f64::from(axis))
                + 0.5
        };
        let x = horizontal(spawner_pos.0.x);
        let z = horizontal(spawner_pos.0.z);
        let y = f64::from(spawner_pos.0.y + rng.random_range(0..3) - 1);
        Vector3::new(x, y, z)
    }

    /// Vanilla `SpawnData.CustomSpawnRules.isValidPosition`. `None` without custom rules.
    pub(super) fn custom_rules_allow(&self, world: &World, pos: &BlockPos) -> Option<bool> {
        let rules = self.custom_spawn_rules.as_ref()?;
        Some(
            light_limit(rules, "block_light_limit")
                .contains(&i32::from(world.get_block_light_level(pos).unwrap_or(0)))
                && light_limit(rules, "sky_light_limit")
                    .contains(&world.get_effective_sky_brightness(pos)),
        )
    }

    /// The entity with its passengers, not yet in the world.
    pub(super) fn create_entity(
        &self,
        entity_type: &'static EntityType,
        pos: Vector3<f64>,
        world: &Arc<World>,
    ) -> Arc<dyn EntityBase> {
        let entity = load_entity(entity_type, pos, &self.entity_to_spawn, world);
        for entity in self_and_passengers(&entity) {
            entity.get_entity().set_pos(pos);
        }
        entity
            .get_entity()
            .set_rotation(rand::random::<f32>() * 360.0, 0.0);
        entity
    }

    pub(super) fn finalize(
        &self,
        entity: &Arc<dyn EntityBase>,
        world: &Arc<World>,
        reason: EntitySpawnReason,
    ) {
        if self.entity_to_spawn.child_tags.len() == 1 && self.has_entity_id() {
            finalize_spawn(entity, world, reason, None);
        }
    }

    /// Vanilla `EquipmentUser.equip`.
    pub(super) fn equip(&self, entity: &Arc<dyn EntityBase>, world: &Arc<World>) {
        let Some(equipment) = &self.equipment else {
            return;
        };
        let Some(mob) = entity.get_mob() else {
            return;
        };
        let Some(loot_table) = equipment
            .get_string("loot_table")
            .and_then(|key| world.get_loot_table(key))
        else {
            return;
        };
        let mob = mob.get_mob_entity();
        let items = loot_table.generate_loot_with_context(
            rand::random(),
            &LootContextParameters {
                world: Some(world),
                this_entity: Some(entity.as_ref()),
                position: Some(entity.get_entity().pos.load()),
                ..Default::default()
            },
        );
        let mut filled = HashSet::new();
        for mut item in items {
            if item.is_empty() {
                continue;
            }
            let slot = item
                .get_data_component::<EquippableImpl>()
                .map_or(EquipmentSlot::MAIN_HAND, |equippable| {
                    equippable.slot.clone()
                });
            if !filled.insert(slot.clone()) {
                continue;
            }
            let equipped = limit_for_slot(&slot, &mut item);
            mob.set_item_slot(&slot, equipped);
            if let Some(chance) = slot_drop_chance(equipment, &slot) {
                mob.living_entity
                    .equipment_drop_chances
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(slot, chance);
            }
        }
    }
}

/// Vanilla `tryAddFreshEntityWithPassengers` and the game event of a spawner.
pub(super) fn add_spawned_entity(
    entity: &Arc<dyn EntityBase>,
    world: &Arc<World>,
    reason: CreatureSpawnReason,
) -> bool {
    let pos = entity.get_entity().pos.load();
    let mut stack = self_and_passengers(entity).into_iter();
    if !stack
        .next()
        .is_some_and(|entity| world.spawn_entity_for(entity, reason))
    {
        return false;
    }
    for passenger in stack {
        world.spawn_entity_for(passenger, reason);
    }
    world.emit_game_event(
        GameEvent::EntityPlace.name(),
        BlockPos::floored_v(pos).to_centered_f64(),
    );
    true
}

/// Vanilla `Mob.spawnAnim`.
pub(super) fn play_spawn_animation(entity: &Arc<dyn EntityBase>, world: &Arc<World>) {
    if entity.get_mob().is_some() {
        world.broadcast_entity_event(
            entity.get_entity(),
            EntityStatus::SilverfishMergeAnim,
            ActorEventID::None,
        );
    }
}

fn light_limit(rules: &NbtCompound, name: &str) -> std::ops::RangeInclusive<i32> {
    match rules.get(name) {
        Some(NbtTag::Compound(range)) => {
            range.get_numeric_int("min_inclusive").unwrap_or(0)
                ..=range.get_numeric_int("max_inclusive").unwrap_or(15)
        }
        Some(NbtTag::IntArray(range)) if range.len() == 2 => range[0]..=range[1],
        Some(NbtTag::List(range)) if range.len() == 2 => {
            range[0].as_numeric_double().unwrap_or(0.0) as i32
                ..=range[1].as_numeric_double().unwrap_or(15.0) as i32
        }
        Some(_) => rules
            .get_numeric_int(name)
            .map_or(0..=15, |value| value..=value),
        None => 0..=15,
    }
}

fn slot_drop_chance(equipment: &NbtCompound, slot: &EquipmentSlot) -> Option<f32> {
    equipment.get_compound("slot_drop_chances").map_or_else(
        || equipment.get_numeric_float("slot_drop_chances"),
        |chances| chances.get_numeric_float(slot.to_name()),
    )
}

#[derive(Clone, Debug)]
pub struct WeightedSpawnData {
    pub data: Arc<SpawnData>,
    pub weight: i32,
}

impl WeightedSpawnData {
    pub(super) fn list_from_nbt(list: &[NbtTag]) -> Vec<Self> {
        list.iter()
            .filter_map(|tag| {
                let entry = tag.extract_compound()?;
                Some(Self {
                    data: Arc::new(SpawnData::from_nbt(entry.get_compound("data")?)),
                    weight: entry.get_numeric_int("weight").unwrap_or(1),
                })
            })
            .collect()
    }

    pub(super) fn list_to_nbt(list: &[Self]) -> NbtTag {
        NbtTag::List(
            list.iter()
                .map(|entry| {
                    let mut nbt = NbtCompound::new();
                    nbt.put_compound("data", entry.data.to_nbt());
                    nbt.put_int("weight", entry.weight);
                    NbtTag::Compound(nbt)
                })
                .collect(),
        )
    }
}

/// Vanilla `WeightedList.getRandom`.
pub(super) fn pick_weighted<T>(entries: &[T], weight: impl Fn(&T) -> i32) -> Option<&T> {
    let weight = |entry: &T| i64::from(weight(entry).max(0));
    let total: i64 = entries.iter().map(weight).sum();
    if total <= 0 {
        return None;
    }
    let mut selection = rand::rng().random_range(0..total);
    entries.iter().find(|entry| {
        selection -= weight(entry);
        selection < 0
    })
}
