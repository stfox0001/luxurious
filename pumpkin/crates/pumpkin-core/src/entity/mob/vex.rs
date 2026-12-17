use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};
use std::sync::{Arc, PoisonError, Weak};

use crossbeam::atomic::AtomicCell;
use pumpkin_data::damage::DamageType;
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::Sound;
use pumpkin_data::tracked_data::vex::DATA_FLAGS_ID;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use rand::RngExt;

use crate::entity::ai::behavior::hunting::{self, Hunt};
use crate::entity::ai::brain::memory::codec::{block_pos_from_tag, block_pos_to_tag};
use crate::entity::ai::control::move_control::MoveControl;
use crate::entity::ai::control::{Control, MoveControlTrait};
use crate::entity::ai::goal::{
    Controls, Goal, look_at_entity::LookAtEntityGoal, swim::SwimGoal, to_goal_ticks,
    track_target::TrackTargetGoal,
};
use crate::entity::ai::target_match::TargetMatch;
use crate::entity::ai::target_predicate::TargetPredicate;
use crate::entity::mob::{
    Mob, MobEntity, raider,
    spawn::{EntitySpawnReason, SpawnGroupData},
};
use crate::entity::projectile::owner::EntityReference;
use crate::entity::{Entity, EntityBase};
use crate::plugin::api::events::entity::entity_target::TargetReason;
use crate::world::World;

const VEX_HUNTS: &[Hunt] = &[Hunt::new(3, TargetMatch::Type(&EntityType::PLAYER), true)];
/// Vanilla `Vex.TICKS_PER_FLAP`, `Mth.ceil((float) (Math.PI * 5.0 / 4.0))`.
const TICKS_PER_FLAP: i32 = 4;
const FLAG_IS_CHARGING: i8 = 1;

pub struct VexEntity {
    pub mob_entity: MobEntity,
    pub owner: EntityReference,
    bound_origin: AtomicCell<Option<BlockPos>>,
    has_limited_life: AtomicBool,
    limited_life_ticks: AtomicI32,
    charging: AtomicBool,
}

impl VexEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let mob_entity = MobEntity::new(entity);
        *mob_entity
            .move_control
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Box::new(VexMoveControl::default());
        let mob_arc = Arc::new(Self {
            mob_entity,
            owner: EntityReference::none(),
            bound_origin: AtomicCell::new(None),
            has_limited_life: AtomicBool::new(false),
            limited_life_ticks: AtomicI32::new(0),
            charging: AtomicBool::new(false),
        });
        let mob_weak: Weak<dyn Mob> = {
            let mob_arc: Arc<dyn Mob> = mob_arc.clone();
            Arc::downgrade(&mob_arc)
        };

        {
            let goal_selector = &mob_arc.mob_entity.goals_selector;
            goal_selector.add_goal(0, Box::new(SwimGoal::default()));
            goal_selector.add_goal(4, Box::new(VexChargeAttackGoal));
            goal_selector.add_goal(8, Box::new(VexRandomMoveGoal));
            goal_selector.add_goal(
                9,
                Box::new(LookAtEntityGoal::new(
                    mob_weak.clone(),
                    &EntityType::PLAYER,
                    3.0,
                    1.0,
                    false,
                )),
            );
            goal_selector.add_goal(
                10,
                Box::new(LookAtEntityGoal::matching(
                    mob_weak,
                    TargetMatch::Mob,
                    8.0,
                    0.02,
                    false,
                )),
            );

            let target_selector = &mob_arc.mob_entity.target_selector;
            target_selector.add_goal(1, raider::revenge_goal());
            target_selector.add_goal(2, Box::new(VexCopyOwnerTargetGoal::default()));
            hunting::apply(target_selector, &mob_arc.mob_entity, VEX_HUNTS);
        };

        mob_arc
    }

    pub fn set_bound_origin(&self, pos: Option<BlockPos>) {
        self.bound_origin.store(pos);
    }

    pub fn set_limited_life(&self, ticks: i32) {
        self.has_limited_life.store(true, Relaxed);
        self.limited_life_ticks.store(ticks, Relaxed);
    }

    fn set_is_charging(&self, charging: bool) {
        if self.charging.swap(charging, Relaxed) != charging {
            self.get_entity()
                .set_synced_data(DATA_FLAGS_ID, i8::from(charging) * FLAG_IS_CHARGING);
        }
    }

    fn has_wanted(&self) -> bool {
        self.mob_entity
            .move_control
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .has_wanted()
    }

    fn set_wanted_position(&self, pos: Vector3<f64>, speed_modifier: f64) {
        self.mob_entity
            .move_control
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_wanted_position(pos.x, pos.y, pos.z, speed_modifier);
    }

    fn owner_target(&self) -> Option<Arc<dyn EntityBase>> {
        let world = self.get_entity().world.load();
        self.owner
            .get(&world)?
            .get_mob()?
            .get_mob_entity()
            .get_target()
    }
}

impl Mob for VexEntity {
    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    fn get_light_level_dependent_magic_value(&self) -> f32 {
        1.0
    }

    fn mob_is_flapping(&self) -> bool {
        self.get_entity().tick_count.load(Relaxed) % TICKS_PER_FLAP == 0
    }

    fn get_mob_gravity(&self) -> f64 {
        0.0
    }

    fn mob_tick(&self, _caller: &dyn EntityBase) {
        self.get_entity().no_physics.store(true, Relaxed);
    }

    fn post_tick(&self) {
        let entity = self.get_entity();
        entity.no_physics.store(false, Relaxed);
        entity.set_has_no_gravity(true);
        if self.has_limited_life.load(Relaxed) && self.limited_life_ticks.fetch_sub(1, Relaxed) <= 1
        {
            self.limited_life_ticks.store(20, Relaxed);
            self.damage(self, 1.0, DamageType::STARVE);
        }
    }

    fn finalize_spawn(
        &self,
        world: &Arc<World>,
        _reason: EntitySpawnReason,
        group_data: Option<SpawnGroupData>,
    ) -> Option<SpawnGroupData> {
        self.mob_entity.set_item_slot(
            &EquipmentSlot::MAIN_HAND,
            ItemStack::new(1, &Item::IRON_SWORD),
        );
        self.mob_entity
            .living_entity
            .equipment_drop_chances
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(EquipmentSlot::MAIN_HAND, 0.0);
        self.default_finalize_spawn(world, group_data)
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        if let Some(origin) = self.bound_origin.load() {
            nbt.put("bound_pos", block_pos_to_tag(origin));
        }
        if self.has_limited_life.load(Relaxed) {
            nbt.put_int("life_ticks", self.limited_life_ticks.load(Relaxed));
        }
        self.owner.write_nbt(nbt, "owner");
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        self.set_bound_origin(nbt.get("bound_pos").and_then(block_pos_from_tag));
        match nbt.get_int("life_ticks") {
            Some(ticks) => self.set_limited_life(ticks),
            None => self.has_limited_life.store(false, Relaxed),
        }
        self.owner.set_uuid(nbt.get_uuid("owner"));
    }
}

fn as_vex(mob: &dyn Mob) -> Option<&VexEntity> {
    mob.cast_any().downcast_ref::<VexEntity>()
}

/// Accelerates straight to the wanted position, through blocks.
#[derive(Default)]
struct VexMoveControl {
    inner: MoveControl,
}

impl Control for VexMoveControl {}

impl MoveControlTrait for VexMoveControl {
    fn tick(&mut self, mob: &dyn Mob) {
        if !self.inner.has_wanted() {
            return;
        }
        let entity = mob.get_entity();
        let pos = entity.pos.load();
        let delta = self.inner.get_wanted_position() - pos;
        let length = delta.length();
        let velocity = entity.velocity.load();
        if length < entity.bounding_box.load().get_average_side_length() {
            self.inner.set_wait();
            entity.velocity.store(velocity * 0.5);
            return;
        }
        let velocity = velocity + delta * (self.inner.get_speed_modifier() * 0.05 / length);
        entity.velocity.store(velocity);
        let towards = mob
            .get_mob_entity()
            .get_target()
            .map_or(velocity, |target| target.get_entity().pos.load() - pos);
        let yaw = -(towards.x.atan2(towards.z) as f32).to_degrees();
        entity.yaw.store(yaw);
        entity.body_yaw.store(yaw);
    }

    fn set_wanted_position(&mut self, x: f64, y: f64, z: f64, speed_modifier: f64) {
        self.inner.set_wanted_position(x, y, z, speed_modifier);
    }

    fn strafe(&mut self, forwards: f32, right: f32) {
        self.inner.strafe(forwards, right);
    }

    fn has_wanted(&self) -> bool {
        self.inner.has_wanted()
    }

    fn get_speed_modifier(&self) -> f64 {
        self.inner.get_speed_modifier()
    }

    fn get_wanted_position(&self) -> Vector3<f64> {
        self.inner.get_wanted_position()
    }

    fn set_wait(&mut self) {
        self.inner.set_wait();
    }
}

struct VexChargeAttackGoal;

impl Goal for VexChargeAttackGoal {
    fn can_start(&mut self, mob: &dyn Mob) -> bool {
        let Some(vex) = as_vex(mob) else {
            return false;
        };
        vex.mob_entity.get_target().is_some_and(|target| {
            let target = target.get_entity();
            target.is_alive()
                && !vex.has_wanted()
                && mob.get_random().random_range(0..to_goal_ticks(7)) == 0
                && vex
                    .get_entity()
                    .pos
                    .load()
                    .squared_distance_to_vec(&target.pos.load())
                    > 4.0
        })
    }

    fn should_continue(&mut self, mob: &dyn Mob) -> bool {
        as_vex(mob).is_some_and(|vex| {
            vex.has_wanted()
                && vex.charging.load(Relaxed)
                && vex
                    .mob_entity
                    .get_target()
                    .is_some_and(|target| target.get_entity().is_alive())
        })
    }

    fn start(&mut self, mob: &dyn Mob) {
        let Some(vex) = as_vex(mob) else {
            return;
        };
        if let Some(target) = vex.mob_entity.get_target() {
            vex.set_wanted_position(target.get_entity().get_eye_pos(), 1.0);
        }
        vex.set_is_charging(true);
        vex.play_entity_sound(Sound::EntityVexCharge, 1.0, 1.0);
    }

    fn stop(&mut self, mob: &dyn Mob) {
        if let Some(vex) = as_vex(mob) {
            vex.set_is_charging(false);
        }
    }

    fn should_run_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn Mob) {
        let Some(vex) = as_vex(mob) else {
            return;
        };
        let Some(target) = vex.mob_entity.get_target() else {
            return;
        };
        let (entity, target_entity) = (vex.get_entity(), target.get_entity());
        if entity
            .bounding_box
            .load()
            .intersects(&target_entity.bounding_box.load())
        {
            vex.do_hurt_target(target.as_ref());
            vex.set_is_charging(false);
        } else if entity
            .pos
            .load()
            .squared_distance_to_vec(&target_entity.pos.load())
            < 9.0
        {
            vex.set_wanted_position(target_entity.get_eye_pos(), 1.0);
        }
    }

    fn controls(&self) -> Controls {
        Controls::MOVE
    }
}

struct VexRandomMoveGoal;

impl Goal for VexRandomMoveGoal {
    fn can_start(&mut self, mob: &dyn Mob) -> bool {
        as_vex(mob).is_some_and(|vex| {
            !vex.has_wanted() && mob.get_random().random_range(0..to_goal_ticks(7)) == 0
        })
    }

    fn should_continue(&mut self, _mob: &dyn Mob) -> bool {
        false
    }

    fn tick(&mut self, mob: &dyn Mob) {
        let Some(vex) = as_vex(mob) else {
            return;
        };
        let entity = vex.get_entity();
        let world = entity.world.load();
        let origin = vex
            .bound_origin
            .load()
            .unwrap_or_else(|| entity.block_pos.load());
        for _ in 0..3 {
            let mut random = mob.get_random();
            let pos = origin.offset(Vector3::new(
                random.random_range(0..15) - 7,
                random.random_range(0..11) - 5,
                random.random_range(0..15) - 7,
            ));
            drop(random);
            if world
                .get_block_state_if_loaded(&pos)
                .is_some_and(pumpkin_data::BlockState::is_air)
            {
                let center = pos.to_centered_f64();
                vex.set_wanted_position(center, 0.25);
                if vex.mob_entity.get_target().is_none() {
                    vex.mob_entity
                        .look_control
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .look_at_with_range(center.x, center.y, center.z, 180.0, 20.0);
                }
                return;
            }
        }
    }

    fn controls(&self) -> Controls {
        Controls::MOVE
    }
}

struct VexCopyOwnerTargetGoal {
    track_target_goal: TrackTargetGoal,
    target_predicate: TargetPredicate,
}

impl Default for VexCopyOwnerTargetGoal {
    fn default() -> Self {
        Self {
            track_target_goal: TrackTargetGoal::with_default(false),
            target_predicate: TargetPredicate::create_non_attackable()
                .ignore_visibility()
                .ignore_distance_scaling_factor(),
        }
    }
}

impl Goal for VexCopyOwnerTargetGoal {
    fn can_start(&mut self, mob: &dyn Mob) -> bool {
        as_vex(mob)
            .and_then(VexEntity::owner_target)
            .is_some_and(|target| {
                self.track_target_goal
                    .can_track(mob, Some(target.as_ref()), &self.target_predicate)
            })
    }

    fn should_continue(&mut self, mob: &dyn Mob) -> bool {
        self.track_target_goal.should_continue(mob)
    }

    fn start(&mut self, mob: &dyn Mob) {
        self.track_target_goal.start_targeting(
            mob,
            as_vex(mob).and_then(VexEntity::owner_target),
            TargetReason::OwnerAttackedTarget,
        );
        self.track_target_goal.start(mob);
    }

    fn stop(&mut self, mob: &dyn Mob) {
        self.track_target_goal.stop(mob);
    }

    fn controls(&self) -> Controls {
        self.track_target_goal.controls()
    }
}
