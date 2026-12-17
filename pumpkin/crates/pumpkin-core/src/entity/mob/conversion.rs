use rand::RngExt;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicI32};

use pumpkin_data::entity::EntityType;
use pumpkin_data::tracked_data::TrackedData;
use pumpkin_data::world::WorldEvent;
use pumpkin_nbt::compound::NbtCompound;

use crate::entity::lightning::LightningBoltEntity;
use crate::entity::mob::Mob;
use crate::entity::r#type::from_type;
use crate::entity::{Entity, EntityBase};
use crate::plugin::api::events::entity::{
    entity_transform::EntityTransformEvent, pig_zap::PigZapEvent, slime_split::SlimeSplitEvent,
};
use crate::world::CreatureSpawnReason;

#[derive(Clone, Copy)]
pub struct ConversionParams {
    pub keep_equipment: bool,
    pub preserve_can_pick_up_loot: bool,
}

impl ConversionParams {
    #[must_use]
    pub const fn single(keep_equipment: bool, preserve_can_pick_up_loot: bool) -> Self {
        Self {
            keep_equipment,
            preserve_can_pick_up_loot,
        }
    }
}

/// What plugins are told about a conversion.
#[derive(Clone, Copy)]
pub struct ConversionReason {
    /// A Bukkit `TransformReason`.
    pub transform: &'static str,
    pub spawn: CreatureSpawnReason,
}

/// Vanilla `Mob.convertTo`: replaces `from`. `None` if a plugin refused.
pub fn convert_to(
    from: &dyn Mob,
    entity_type: &'static EntityType,
    params: ConversionParams,
    reason: ConversionReason,
    after_conversion: impl FnOnce(&dyn Mob),
) -> Option<Arc<dyn EntityBase>> {
    let converted = create_converted(from, entity_type, params)?;
    after_conversion(converted.get_mob()?);
    let entities = [converted];
    if transform_refused(from, &entities, reason.transform) {
        return None;
    }
    let [converted] = entities;
    replace_with(from, &converted, reason.spawn);
    Some(converted)
}

pub fn create_converted(
    from: &dyn Mob,
    entity_type: &'static EntityType,
    params: ConversionParams,
) -> Option<Arc<dyn EntityBase>> {
    let from_entity = from.get_entity();
    if from_entity.is_removed() {
        return None;
    }
    let world = from_entity.world.load();
    let converted = from_type(
        entity_type,
        from_entity.pos.load(),
        &world,
        uuid::Uuid::new_v4(),
    );
    convert_single(from, converted.get_mob()?, params);
    Some(converted)
}

pub fn replace_with(from: &dyn Mob, converted: &Arc<dyn EntityBase>, reason: CreatureSpawnReason) {
    let from_entity = from.get_entity();
    let leash_holder = from_entity.get_leash_holder();
    from_entity
        .world
        .load_full()
        .spawn_entity_for(converted.clone(), reason);
    if let Some(holder) = leash_holder {
        converted.get_entity().attach_leash(&holder);
    }
    from_entity.remove_with_cause(crate::entity::EntityRemoveCause::Transformation);
}

/// Fires `EntityTransformEvent` for the mobs that are to replace `from`.
pub fn transform_refused(
    from: &dyn Mob,
    converted: &[Arc<dyn EntityBase>],
    reason: &'static str,
) -> bool {
    let from_entity = from.get_entity();
    let world = from_entity.world.load();
    world.with_unplaced_entities(converted, || {
        world.cancelled_by_plugin(|| EntityTransformEvent {
            entity_id: from_entity.entity_id,
            new_entity_ids: converted
                .iter()
                .map(|entity| entity.get_entity().entity_id)
                .collect(),
            transform_reason: reason,
            cancelled: false,
        })
    })
}

/// Fires `PigZapEvent` for a mob that lightning is about to turn into `converted`.
pub fn zap_refused(
    from: &dyn Mob,
    lightning: &LightningBoltEntity,
    converted: &Arc<dyn EntityBase>,
) -> bool {
    let from_entity = from.get_entity();
    let world = from_entity.world.load();
    world.with_unplaced_entity(converted, || {
        world.cancelled_by_plugin(|| PigZapEvent {
            entity_id: from_entity.entity_id,
            lightning_id: lightning.get_entity().entity_id,
            pig_zombie_id: converted.get_entity().entity_id,
            cancelled: false,
        })
    })
}

/// Vanilla `AbstractCubeMob.remove`: a dead cube leaves `count` cubes of half its size.
///
/// Removal already detached its riders and leash, so only the common data is copied.
pub fn split_cube(from: &dyn Mob, size: i32, count: i32, set_up: impl Fn(&dyn Mob, i32)) {
    let living = &from.get_mob_entity().living_entity;
    let entity = &living.entity;
    if size <= 1 || living.health.load() > 0.0 {
        return;
    }
    let world = entity.world.load_full();
    let count = world
        .plugin_event(|| SlimeSplitEvent {
            entity_id: entity.entity_id,
            count,
            cancelled: false,
        })
        .map_or(count, |event| if event.cancelled { 0 } else { event.count });
    let pos = entity.pos.load();
    let xz_offset = entity.entity_dimension.load().width / 2.0;
    let mut cubes = Vec::new();
    for i in 0..count {
        let xd = ((i % 2) as f32 - 0.5) * xz_offset;
        let zd = ((i / 2) as f32 - 0.5) * xz_offset;
        let cube = from_type(entity.entity_type, pos, &world, uuid::Uuid::new_v4());
        let Some(to) = cube.get_mob() else {
            return;
        };
        convert_common(from, to, ConversionParams::single(false, false));
        set_up(to, size / 2);
        let cube_entity = cube.get_entity();
        cube_entity.set_pos(pos.add_raw(f64::from(xd), 0.5, f64::from(zd)));
        cube_entity.set_rotation(from.get_random().random_range(0.0..360.0), 0.0);
        cubes.push(cube);
    }
    if cubes.is_empty() || transform_refused(from, &cubes, "SPLIT") {
        return;
    }
    for cube in cubes {
        world.spawn_entity_for(cube, CreatureSpawnReason::SlimeSplit);
    }
}

fn convert_single(from: &dyn Mob, to: &dyn Mob, params: ConversionParams) {
    let from_mob = from.get_mob_entity();
    let to_mob = to.get_mob_entity();
    let from_living = &from_mob.living_entity;
    let to_living = &to_mob.living_entity;
    let from_entity = &from_living.entity;
    let to_entity = &to_living.entity;

    to_entity.set_rotation(from_entity.yaw.load(), from_entity.pitch.load());
    to_entity.velocity.store(from_entity.velocity.load());

    if params.keep_equipment {
        let mut from_equipment = from_living
            .entity_equipment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut to_equipment = to_living
            .entity_equipment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (slot, stack) in std::mem::take(&mut from_equipment.equipment) {
            if stack.is_empty() {
                continue;
            }
            to_equipment.put(&slot, stack);
            let chance = from_mob.drop_chance(&slot);
            to_living
                .equipment_drop_chances
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(slot, chance);
        }
    }

    to_entity
        .fall_distance
        .store(from_living.entity.fall_distance.load());
    to_entity
        .fall_flying
        .store(from_entity.fall_flying.load(Relaxed), Relaxed);
    to_living
        .last_hurt_by_player
        .store(from_living.last_hurt_by_player.load());
    to_living.last_hurt_by_player_memory_time.store(
        from_living.last_hurt_by_player_memory_time.load(Relaxed),
        Relaxed,
    );
    to_entity.body_yaw.store(from_entity.body_yaw.load());
    to_entity
        .on_ground
        .store(from_entity.on_ground.load(Relaxed), Relaxed);

    convert_common(from, to, params);
}

fn convert_common(from: &dyn Mob, to: &dyn Mob, params: ConversionParams) {
    let from_mob = from.get_mob_entity();
    let to_mob = to.get_mob_entity();
    let from_living = &from_mob.living_entity;
    let to_living = &to_mob.living_entity;
    let from_entity = &from_living.entity;
    let to_entity = &to_living.entity;

    to_living.set_absorption(from_living.absorption.load());
    let effects: Vec<_> = from_living
        .active_effects
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .values()
        .cloned()
        .collect();
    for effect in effects {
        to_living.add_effect(effect);
    }

    if from_living.is_baby() {
        to.spawn_as_baby();
    }
    if let (Some(from_ageable), Some(to_ageable)) = (from.as_ageable(), to.as_ageable()) {
        to_ageable.set_age(from_ageable.get_age());
        let from_data = from_ageable.get_ageable_data();
        let to_data = to_ageable.get_ageable_data();
        to_data
            .forced_age
            .store(from_data.forced_age.load(Relaxed), Relaxed);
        to_data
            .forced_age_timer
            .store(from_data.forced_age_timer.load(Relaxed), Relaxed);
    }

    if params.preserve_can_pick_up_loot {
        to_mob.set_can_pick_up_loot(from_mob.can_pick_up_loot());
    }
    to_mob.set_left_handed(from_mob.is_left_handed());
    to_mob.set_no_ai(from_mob.is_no_ai());
    if from_mob.persistence_required.load(Relaxed) {
        to_mob.persistence_required.store(true, Relaxed);
    }

    to_entity.set_custom_name_visible(from_entity.custom_name_visible.load(Relaxed));
    to_entity.set_on_fire(from_entity.is_on_fire());
    to_entity.set_invulnerable(from_entity.invulnerable.load(Relaxed));
    to_living
        .hurt_cooldown
        .store(from_living.hurt_cooldown.load(Relaxed), Relaxed);
    to_entity.set_has_no_gravity(from_entity.has_no_gravity.load(Relaxed));
    to_entity
        .portal_cooldown
        .store(from_entity.portal_cooldown.load(Relaxed), Relaxed);
    to_entity.set_silent(from_entity.silent.load(Relaxed));
    to_entity
        .scoreboard_tags
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .extend(
            from_entity
                .scoreboard_tags
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .cloned(),
        );

    if let Some(custom_name) = &**from_entity.custom_name.load() {
        to_entity.set_custom_name(custom_name.clone());
    }
    let custom_data = from_entity
        .custom_data
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    *to_entity
        .custom_data
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = custom_data;
    let bukkit_values = from_entity
        .bukkit_values
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    *to_entity
        .bukkit_values
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = bukkit_values;
}

const NOT_CONVERTING: i32 = -1;

/// Counts how long a mob stays afflicted, then how long it takes to convert.
pub struct ConversionTracker {
    converting_data: TrackedData,
    affliction_time_tag: &'static str,
    total_affliction_time: i32,
    conversion_time_tag: &'static str,
    total_conversion_time: i32,
    affliction_time: AtomicI32,
    conversion_time: AtomicI32,
    converting: AtomicBool,
}

impl ConversionTracker {
    #[must_use]
    pub const fn new(
        converting_data: TrackedData,
        affliction_time_tag: &'static str,
        total_affliction_time: i32,
        conversion_time_tag: &'static str,
        total_conversion_time: i32,
    ) -> Self {
        Self {
            converting_data,
            affliction_time_tag,
            total_affliction_time,
            conversion_time_tag,
            total_conversion_time,
            affliction_time: AtomicI32::new(0),
            conversion_time: AtomicI32::new(0),
            converting: AtomicBool::new(false),
        }
    }

    /// Runs `convert` once the conversion time runs out.
    pub fn tick(&self, mob: &dyn Mob, afflicted: bool, convert: impl FnOnce()) {
        let entity = mob.get_entity();
        if !entity.is_alive() || mob.get_mob_entity().is_no_ai() {
            return;
        }
        if !afflicted {
            self.affliction_time.store(NOT_CONVERTING, Relaxed);
            self.set_converting(entity, false);
        } else if self.is_converting() {
            if self.conversion_time.fetch_sub(1, Relaxed) - 1 < 0 {
                convert();
            }
        } else if self.affliction_time.fetch_add(1, Relaxed) + 1 >= self.total_affliction_time {
            self.start_conversion(entity, self.total_conversion_time);
        }
    }

    /// Vanilla `ConversionTracker.tick` with `doConversion`: converts to `converts_to`, keeping the
    /// equipment, then runs `post_conversion` and plays `conversion_sound` unless silent.
    pub fn tick_conversion(
        &self,
        mob: &dyn Mob,
        afflicted: bool,
        converts_to: &'static EntityType,
        conversion_sound: WorldEvent,
        reason: ConversionReason,
        post_conversion: impl FnOnce(&dyn Mob),
    ) {
        self.tick(mob, afflicted, || {
            let world = mob.get_entity().world.load_full();
            let converted = convert_to(
                mob,
                converts_to,
                ConversionParams::single(true, true),
                reason,
                |converted| {
                    post_conversion(converted);
                    let converted = converted.get_entity();
                    if !converted.is_silent() {
                        world.sync_world_event(conversion_sound, converted.block_pos.load(), 0);
                    }
                },
            );
            if converted.is_none() {
                self.conversion_time
                    .store(self.total_conversion_time, Relaxed);
            }
        });
    }

    #[must_use]
    pub fn is_converting(&self) -> bool {
        self.converting.load(Relaxed)
    }

    fn set_converting(&self, entity: &Entity, converting: bool) {
        if self.converting.swap(converting, Relaxed) != converting {
            entity.set_synced_data(self.converting_data, converting);
        }
    }

    pub fn start_conversion(&self, entity: &Entity, time: i32) {
        self.conversion_time.store(time, Relaxed);
        self.set_converting(entity, true);
    }

    pub fn write_nbt(&self, nbt: &mut NbtCompound, afflicted: bool) {
        nbt.put_int(
            self.conversion_time_tag,
            if self.is_converting() {
                self.conversion_time.load(Relaxed)
            } else {
                NOT_CONVERTING
            },
        );
        nbt.put_int(
            self.affliction_time_tag,
            if afflicted {
                self.affliction_time.load(Relaxed)
            } else {
                NOT_CONVERTING
            },
        );
    }

    pub fn read_nbt(&self, entity: &Entity, nbt: &NbtCompound) {
        self.affliction_time
            .store(nbt.get_int(self.affliction_time_tag).unwrap_or(0), Relaxed);
        match nbt
            .get_int(self.conversion_time_tag)
            .unwrap_or(NOT_CONVERTING)
        {
            NOT_CONVERTING => self.set_converting(entity, false),
            time => self.start_conversion(entity, time),
        }
    }
}
