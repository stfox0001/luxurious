use pumpkin_data::{entity::EntityType, world::WorldEvent};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::vector3::Vector3;

use crate::{
    entity::{
        Entity, EntityBase,
        area_effect_cloud::{AreaEffectCloudEntity, Cloud},
        boss::ender_dragon::EnderDragonPart,
        living::LivingEntity,
        projectile::{HurtingProjectile, ProjectileHit, ThrownItemEntity, owner::ProjectileOwner},
    },
    server::Server,
    world::World,
};

pub const SPLASH_RANGE: f64 = 4.0;
const SPLASH_RANGE_Y: f64 = 2.0;
const SPLASH_RANGE_SQ: f64 = SPLASH_RANGE * SPLASH_RANGE;

pub struct DragonFireballEntity {
    pub thrown: HurtingProjectile,
}

impl DragonFireballEntity {
    #[must_use]
    pub const fn new(entity: Entity) -> Self {
        let thrown = ThrownItemEntity {
            entity,
            owner: ProjectileOwner::none(),
            gravity: 0.0,
        };
        Self {
            thrown: HurtingProjectile::new(thrown, HurtingProjectile::DEFAULT_ACCELERATION_POWER),
        }
    }

    /// Mirrors `new DragonFireball(level, mob, direction)` followed by positioning by the caller.
    #[must_use]
    pub fn new_shot(entity: Entity, shooter: &Entity, direction: Vector3<f64>) -> Self {
        let thrown = HurtingProjectile::new(
            ThrownItemEntity::owned(entity, shooter, 0.0),
            HurtingProjectile::DEFAULT_ACCELERATION_POWER,
        );
        thrown.assign_directional_movement(direction);
        Self { thrown }
    }

    fn is_owned_entity(&self, other: &dyn EntityBase) -> bool {
        if self.thrown.owner.matches(other.get_entity()) {
            return true;
        }
        if let Some(part) = other.cast_any().downcast_ref::<EnderDragonPart>() {
            return self.thrown.owner.uuid() == Some(part.dragon_uuid);
        }
        false
    }
}

impl EntityBase for DragonFireballEntity {
    fn can_hit(&self) -> bool {
        super::is_redirectable(self.get_entity())
    }

    fn get_projectile_owner(&self) -> Option<&ProjectileOwner> {
        Some(&self.thrown.owner)
    }

    fn on_deflection(&self, by_attack: bool) {
        self.thrown.on_deflection(by_attack);
    }

    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        self.thrown.write_nbt(nbt);
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        self.thrown.read_nbt(nbt);
    }

    fn tick(&self, caller: &dyn EntityBase, server: &Server) {
        self.thrown.process_tick(
            caller,
            server,
            HurtingProjectile::INERTIA,
            HurtingProjectile::LIQUID_INERTIA,
            false,
            |other| !self.is_owned_entity(other),
        );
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
        if let ProjectileHit::Entity { ref entity, .. } = hit
            && self.is_owned_entity(entity.as_ref())
        {
            return;
        }

        let entity = self.get_entity();
        let world = entity.world.load();
        let fireball_pos = entity.pos.load();
        let search_box =
            entity
                .bounding_box
                .load()
                .expand(SPLASH_RANGE, SPLASH_RANGE_Y, SPLASH_RANGE);

        let cloud_pos = splash_cloud_pos(&world, &search_box, fireball_pos);

        let owner = self.thrown.owner.get(&world);
        let living_owner = owner
            .as_ref()
            .filter(|o| o.get_living_entity().is_some())
            .map(|o| o.get_entity());

        let cloud_entity = Entity::new(world.clone(), cloud_pos, &EntityType::AREA_EFFECT_CLOUD);
        let cloud = AreaEffectCloudEntity::create(
            cloud_entity,
            living_owner,
            Cloud {
                radius_per_tick: (7.0 - 3.0) / 600.0,
                ..Cloud::dragon_breath(3.0, 600, 1)
            },
        );

        let splash_data = if entity.is_silent() { -1 } else { 1 };
        world.sync_world_event(
            WorldEvent::ParticlesDragonFireballSplash,
            entity.block_pos.load(),
            splash_data,
        );
        world.spawn_entity(cloud);
    }
}

/// Where the breath cloud of a fireball at `fireball_pos` goes: vanilla `DragonFireball.onHit`
/// takes one `getEntitiesOfClass(LivingEntity.class, box)` list (no spectators, players among the
/// others in section order, no alive or owner test) and moves the cloud to the first entity
/// nearer than 4 blocks.
pub(crate) fn splash_cloud_pos(
    world: &World,
    search_box: &BoundingBox,
    fireball_pos: Vector3<f64>,
) -> Vector3<f64> {
    world
        .get_all_at_box(search_box)
        .into_iter()
        .filter(|candidate| candidate.get_living_entity().is_some() && !candidate.is_spectator())
        .map(|candidate| candidate.get_entity().pos.load())
        .find(|pos| fireball_pos.squared_distance_to_vec(pos) < SPLASH_RANGE_SQ)
        .unwrap_or(fireball_pos)
}
