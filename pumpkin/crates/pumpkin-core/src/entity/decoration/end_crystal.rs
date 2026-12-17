use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::entity::{
    Entity, EntityBase,
    ai::brain::memory::codec::{block_pos_from_tag, block_pos_to_tag},
    living::LivingEntity,
};
use crate::plugin::api::events::entity::explosion_prime::ExplosionPrimeEvent;
use crate::world::{Explosion, ExplosionInteraction};
use pumpkin_data::{
    damage::DamageType,
    tag::{self, Taggable},
};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::{position::BlockPos, vector3::Vector3};

pub struct EndCrystalEntity {
    entity: Entity,
    beam_target: Mutex<Option<BlockPos>>,
    show_bottom: AtomicBool,
    invulnerable: AtomicBool,
}

impl EndCrystalEntity {
    #[must_use]
    pub const fn new(mut entity: Entity) -> Self {
        entity.blocks_building = true;
        Self {
            entity,
            beam_target: Mutex::new(None),
            show_bottom: AtomicBool::new(false),
            invulnerable: AtomicBool::new(false),
        }
    }

    pub fn set_show_bottom(&self, show_bottom: bool) {
        self.show_bottom.store(show_bottom, Ordering::Relaxed);
        self.entity.set_synced_data(
            pumpkin_data::tracked_data::end_crystal::SHOW_BOTTOM,
            show_bottom,
        );
    }

    pub fn show_bottom(&self) -> bool {
        self.show_bottom.load(Ordering::Relaxed)
    }

    pub fn set_beam_target(&self, beam_target: Option<BlockPos>) {
        *self
            .beam_target
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = beam_target;
        self.entity.set_synced_data(
            pumpkin_data::tracked_data::end_crystal::BEAM_TARGET,
            beam_target,
        );
    }

    pub fn beam_target(&self) -> Option<BlockPos> {
        *self
            .beam_target
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn set_invulnerable(&self, invulnerable: bool) {
        self.invulnerable.store(invulnerable, Ordering::Relaxed);
    }

    pub fn is_invulnerable(&self) -> bool {
        self.invulnerable.load(Ordering::Relaxed)
    }
}

impl EntityBase for EndCrystalEntity {
    fn can_hit(&self) -> bool {
        true
    }

    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        if let Some(target) = self.beam_target() {
            nbt.put("beam_target", block_pos_to_tag(target));
        }
        nbt.put_bool("ShowBottom", self.show_bottom());
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        self.set_beam_target(nbt.get("beam_target").and_then(block_pos_from_tag));
        self.set_show_bottom(nbt.get_bool("ShowBottom").unwrap_or(true));
    }

    fn damage_with_context(
        &self,
        _caller: &dyn EntityBase,
        amount: f32,
        damage_type: DamageType,
        position: Option<Vector3<f64>>,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> bool {
        if self.is_invulnerable()
            || self.entity.is_removed()
            || crate::plugin::api::events::entity::entity_damage::EntityDamageEvent::ask(
                &self.entity,
                amount,
                damage_type,
                position,
                source,
                cause,
            )
            .is_none()
        {
            return false;
        }

        let world = self.entity.world.load();
        if damage_type.has_tag(&tag::DamageType::MINECRAFT_IS_EXPLOSION) {
            // Paper EndCrystal.hurtServer (EndCrystal.java:136): remove(KILLED, DEATH).
            self.entity
                .fire_remove_event(crate::entity::EntityRemoveCause::Death);
            if !world.discard_entity(self) {
                return false;
            }
        } else {
            let Some((power, fire)) = ExplosionPrimeEvent::ask(&world, &self.entity, 6.0, false)
            else {
                return false;
            };
            let crystal = world.get_entity_by_id(self.entity.entity_id);
            // Paper EndCrystal.hurtServer (EndCrystal.java:133): remove(KILLED, EXPLODE) before
            // the explosion.
            self.entity
                .fire_remove_event(crate::entity::EntityRemoveCause::Explode);
            let Some(crystal) = crystal.filter(|_| world.discard_entity(self)) else {
                return false;
            };
            let pos = self.entity.pos.load();
            let cause =
                cause.and_then(|cause| world.get_entity_by_id(cause.get_entity().entity_id));
            let explosion = Explosion::new(
                power,
                pos,
                world.get_block_interaction(ExplosionInteraction::Block),
            )
            .with_source(self)
            .with_fire(fire);
            // Without an attacker nobody gets the credit.
            let explosion = explosion.with_indirect_source(cause);
            world.with_unplaced_entity(&crystal, || world.run_explosion(&explosion));
        }

        if let Some(ref fight_mutex) = world.dragon_fight {
            crate::world::dragon_fight::DragonFight::on_crystal_destroyed_by(
                fight_mutex,
                &world,
                self.entity.entity_uuid,
                Some((
                    self.entity.entity_id,
                    self.entity.block_pos.load(),
                    cause.or(source),
                )),
            );
        }

        true
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }
}
