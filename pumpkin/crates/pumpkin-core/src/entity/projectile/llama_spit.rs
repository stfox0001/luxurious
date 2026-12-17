use crate::entity::projectile::owner::ProjectileOwner;
use std::sync::atomic::Ordering;

use pumpkin_data::damage::DamageType;
use pumpkin_util::math::vector3::Vector3;

use crate::{
    entity::{
        Entity, EntityBase, EntityRemoveCause,
        living::LivingEntity,
        projectile::{
            HitOutcome, ProjectileHit, ThrownItemEntity, get_hit_result_on_move_vector,
            hit_target_or_deflect_self, update_rotation,
        },
    },
    server::Server,
    world::World,
};
use pumpkin_protocol::java::client::play::CEntityVelocity;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::clip::ClipBlock;

/// `findBlocksIn(getBoundingBox()).filterState(isAir)` matched something: some block in the
/// (inclusive, floored) box is air.
fn touches_air(world: &World, entity: &Entity) -> bool {
    let bounding_box = entity.bounding_box.load();
    let min = bounding_box.min.floor_to_i32();
    let max = bounding_box.max.floor_to_i32();
    for x in min.x..=max.x {
        for y in min.y..=max.y {
            for z in min.z..=max.z {
                if world.get_block_state(&BlockPos::new(x, y, z)).is_air() {
                    return true;
                }
            }
        }
    }
    false
}

pub const LLAMA_SPIT_GRAVITY: f64 = 0.06;

pub struct LlamaSpitEntity {
    pub thrown: ThrownItemEntity,
}

impl LlamaSpitEntity {
    #[must_use]
    pub const fn new(entity: Entity) -> Self {
        let thrown = ThrownItemEntity {
            entity,
            owner: ProjectileOwner::none(),
            gravity: LLAMA_SPIT_GRAVITY,
        };

        Self { thrown }
    }

    #[must_use]
    pub fn new_shot(entity: Entity, shooter: &Entity) -> Self {
        let owner_pos = shooter.pos.load();
        let body_yaw_rad = f64::from(shooter.body_yaw.load()).to_radians();
        let bb_width = f64::from(shooter.entity_dimension.load().width);
        let offset = f64::midpoint(bb_width, 1.0);
        let x = owner_pos.x - offset * body_yaw_rad.sin();
        let y = owner_pos.y + shooter.get_eye_height() - 0.1;
        let z = owner_pos.z + offset * body_yaw_rad.cos();
        entity.set_pos(Vector3::new(x, y, z));

        let thrown = ThrownItemEntity {
            entity,
            owner: ProjectileOwner::new(Some(shooter)),
            gravity: LLAMA_SPIT_GRAVITY,
        };

        Self { thrown }
    }
}

impl EntityBase for LlamaSpitEntity {
    fn get_projectile_owner(&self) -> Option<&ProjectileOwner> {
        Some(&self.thrown.owner)
    }

    /// Paper `LlamaSpit.tick` (LlamaSpit.java:44-62), not the generic thrown-item tick: the hit
    /// comes first (only a block hit discards, with HIT, LlamaSpit.java:86; an entity hit only
    /// deals damage, :69-79), then a spit whose box touches no air is discarded with DESPAWN
    /// (:55), then one in water (:57), else drag, gravity and the move.
    fn tick(&self, caller: &dyn EntityBase, server: &Server) {
        let entity = self.get_entity();
        // super.tick(): the base tick (fluid state included).
        entity.tick(caller, server);
        if entity.is_removed() {
            return;
        }
        let world = entity.world.load();
        self.thrown.owner.tick(entity);

        let movement = entity.velocity.load();
        let hit = get_hit_result_on_move_vector(
            caller,
            |other| self.thrown.can_hit_entity(&world, other),
            ClipBlock::Collider,
        );
        if let Some(hit) = hit
            && entity.is_alive()
        {
            let block_hit = matches!(hit, ProjectileHit::Block { .. });
            if hit_target_or_deflect_self(caller, hit, server) == HitOutcome::Hit && block_hit {
                entity.remove_with_cause(EntityRemoveCause::Hit);
            }
        }
        if entity.is_removed() {
            return;
        }
        let new_pos = entity.pos.load() + movement;
        update_rotation(entity, false);
        if !touches_air(&world, entity) || entity.touching_water.load(Ordering::Relaxed) {
            entity.remove_with_cause(EntityRemoveCause::Despawn);
            return;
        }
        let mut velocity = movement * f64::from(0.99f32);
        if !entity.has_no_gravity() {
            velocity.y -= LLAMA_SPIT_GRAVITY;
        }
        entity.velocity.store(velocity);
        entity.set_pos(new_pos);
        let packet = CEntityVelocity::new(entity.entity_id.into(), velocity);
        world.broadcast_to_chunk(entity.chunk_pos.load(), &packet);
    }

    fn get_entity(&self) -> &Entity {
        self.thrown.get_entity()
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }

    fn on_hit(&self, hit: ProjectileHit) {
        if let ProjectileHit::Entity {
            ref entity,
            hit_pos,
            ..
        } = hit
        {
            let world = self.get_entity().world.load();
            // Paper LlamaSpit.onHitEntity (:73): only a living owner makes the spit hurt.
            let Some(owner) = self
                .thrown
                .owner
                .get(&world)
                .filter(|owner| owner.get_living_entity().is_some())
            else {
                return;
            };
            let owner = Some(owner);

            let _ = entity.damage_with_context(
                entity.as_ref(),
                1.0,
                DamageType::SPIT,
                Some(hit_pos),
                Some(self),
                owner.as_deref(),
            );
        }
    }
}
