use crate::entity::projectile::owner::ProjectileOwner;
use crate::{
    entity::{
        Entity, EntityBase,
        projectile::{
            ProjectileHit, ThrownItemEntity, get_hit_result_on_move_vector,
            hit_target_or_deflect_self, update_rotation,
        },
    },
    server::Server,
    world::{World, game_event::GameEventContext},
};
use crossbeam::atomic::AtomicCell;
use pumpkin_data::damage::DamageType;
use pumpkin_data::data_component_impl::FireworksImpl;
use pumpkin_data::entity::EntityStatus;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::bedrock::server::actor_event::ActorEventID;
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_protocol::codec::optional_int::OptionalInt;
use pumpkin_util::{
    math::vector3::Vector3,
    random::{RandomGenerator, RandomImpl, get_seed, xoroshiro128::Xoroshiro},
};
use pumpkin_world::clip::{ClipBlock, ClipContext, ClipFluid};
use std::sync::{
    RwLock,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use uuid::Uuid;

const GRAVITY: f64 = 0.0;

pub struct FireworkRocketEntity {
    pub entity: ThrownItemEntity,
    life: AtomicU32,
    life_time: AtomicU32,
    item_stack: RwLock<ItemStack>,
    attached_to_entity: Option<i32>,
    shot_at_angle: AtomicBool,
    /// Who used the item, only for plugins.
    spawning_entity: AtomicCell<Option<Uuid>>,
}

impl FireworkRocketEntity {
    fn compute_lifetime(stack: &ItemStack, random: &mut RandomGenerator) -> u32 {
        let flight_count = 1 + stack
            .get_data_component::<FireworksImpl>()
            .map_or(0, |fw| fw.flight_duration.max(0) as u32);
        10 * flight_count + random.next_bounded_i32(6) as u32 + random.next_bounded_i32(7) as u32
    }

    pub fn new(entity: Entity) -> Self {
        Self::new_with_stack(entity, ItemStack::new(1, &Item::FIREWORK_ROCKET))
    }

    pub fn new_with_stack(entity: Entity, stack: ItemStack) -> Self {
        let mut random = RandomGenerator::Xoroshiro(Xoroshiro::from_seed(get_seed()));
        let life_time = Self::compute_lifetime(&stack, &mut random);

        entity.set_velocity(Vector3::new(
            random.next_triangular(0.0, 0.002_297),
            0.05,
            random.next_triangular(0.0, 0.002_297),
        ));
        Self {
            entity: ThrownItemEntity {
                entity,
                owner: ProjectileOwner::none(),
                gravity: GRAVITY,
            },
            life: 0.into(),
            life_time: life_time.into(),
            item_stack: RwLock::new(stack),
            attached_to_entity: None,
            shot_at_angle: AtomicBool::new(false),
            spawning_entity: AtomicCell::new(None),
        }
    }

    pub fn new_with_owner(entity: Entity, owner: &Entity, stack: ItemStack) -> Self {
        let mut rocket = Self::new_with_stack(entity, stack);
        rocket.entity.owner = ProjectileOwner::new(Some(owner));
        rocket
    }

    pub fn new_shot(entity: Entity, shooter: &Entity) -> Self {
        Self::new_shot_with_stack(entity, shooter, ItemStack::new(1, &Item::FIREWORK_ROCKET))
    }

    pub fn new_shot_with_stack(entity: Entity, shooter: &Entity, stack: ItemStack) -> Self {
        let mut random = RandomGenerator::Xoroshiro(Xoroshiro::from_seed(get_seed()));
        let life_time = Self::compute_lifetime(&stack, &mut random);

        let thrown = ThrownItemEntity::new(entity, shooter, GRAVITY);
        thrown.entity.set_velocity(Vector3::new(
            random.next_triangular(0.0, 0.002_297),
            0.05,
            random.next_triangular(0.0, 0.002_297),
        ));

        Self {
            entity: thrown,
            life: 0.into(),
            life_time: life_time.into(),
            item_stack: RwLock::new(stack),
            attached_to_entity: Some(shooter.entity_id),
            shot_at_angle: AtomicBool::new(false),
            spawning_entity: AtomicCell::new(None),
        }
    }

    pub fn new_shot_at_angle(entity: Entity, shooter: &Entity, stack: ItemStack) -> Self {
        let mut random = RandomGenerator::Xoroshiro(Xoroshiro::from_seed(get_seed()));
        let life_time = Self::compute_lifetime(&stack, &mut random);

        let thrown = ThrownItemEntity::new(entity, shooter, GRAVITY);
        Self {
            entity: thrown,
            life: 0.into(),
            life_time: life_time.into(),
            item_stack: RwLock::new(stack),
            attached_to_entity: None,
            shot_at_angle: AtomicBool::new(true),
            spawning_entity: AtomicCell::new(None),
        }
    }

    pub fn set_shot_at_angle(&self, shot_at_angle: bool) {
        self.shot_at_angle.store(shot_at_angle, Ordering::Relaxed);
    }

    pub fn set_spawning_entity(&self, entity: &Entity) {
        self.spawning_entity.store(Some(entity.entity_uuid));
    }

    fn item(&self) -> ItemStack {
        self.item_stack
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn explosion_count(&self) -> usize {
        self.item_stack
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_data_component::<FireworksImpl>()
            .map_or(0, |fireworks| fireworks.explosions.len())
    }

    pub fn explode_and_remove(&self, world: &World) {
        let entity = self.get_entity();
        if world.cancelled_by_plugin(|| {
            crate::plugin::api::events::entity::firework_explode::FireworkExplodeEvent {
                entity_id: entity.entity_id,
                cancelled: false,
            }
        }) {
            entity.remove();
            return;
        }
        world.send_entity_status(
            entity,
            EntityStatus::FireworksExplode,
            ActorEventID::FireworksExplode,
        );
        world.emit_game_event_with_context(
            GameEvent::Explode.name(),
            entity.pos.load(),
            &GameEventContext {
                source_entity: self.entity.owner.get(world).as_deref(),
            },
        );
        self.deal_explosion_damage(world);

        entity.remove_with_cause(crate::entity::EntityRemoveCause::Explode);
    }

    fn deal_explosion_damage(&self, world: &World) {
        let explosion_count = self.explosion_count();
        if explosion_count == 0 {
            return;
        }

        let damage_amount = 5.0 + (explosion_count as f32) * 2.0;
        let entity = self.get_entity();
        let owner = self.entity.owner.get(world);

        if let Some(attached_id) = self.attached_to_entity
            && let Some(attached) = world.get_entity_by_id(attached_id)
        {
            let _ = attached.damage_with_context(
                attached.as_ref(),
                damage_amount,
                DamageType::FIREWORKS,
                Some(entity.pos.load()),
                Some(self),
                owner.as_deref(),
            );
        }

        let rocket_pos = entity.pos.load();
        let search_box = entity.bounding_box.load().expand(5.0, 5.0, 5.0);
        // `getEntitiesOfClass(LivingEntity.class, box)`: one section walk with the players among
        // the other entities, no spectators.
        let targets = world.get_all_at_box(&search_box);

        for target in targets {
            let target_entity = target.get_entity();
            if target_entity.entity_id == entity.entity_id
                || Some(target_entity.entity_id) == self.attached_to_entity
                || target.get_living_entity().is_none()
                || target.is_spectator()
            {
                continue;
            }
            let target_pos = target_entity.pos.load();
            let dist_sq = rocket_pos.squared_distance_to_vec(&target_pos);
            if dist_sq > 25.0 {
                continue;
            }
            let height = f64::from(target_entity.height());
            let can_see = [0.0, 0.5].into_iter().any(|part| {
                let to = target_pos.add_raw(0.0, height * part, 0.0);
                world
                    .clip(&ClipContext::new(
                        rocket_pos,
                        to,
                        ClipBlock::Collider,
                        ClipFluid::None,
                    ))
                    .is_miss
            });
            if !can_see {
                continue;
            }
            // `distanceTo` is a float distance; the hit is dealt even when the damage is 0.
            let xd = (rocket_pos.x - target_pos.x) as f32;
            let yd = (rocket_pos.y - target_pos.y) as f32;
            let zd = (rocket_pos.z - target_pos.z) as f32;
            let dist = (xd * xd + yd * yd + zd * zd).sqrt();
            let damage = damage_amount * ((5.0 - f64::from(dist)) / 5.0).sqrt() as f32;
            let _ = target.damage_with_context(
                target.as_ref(),
                damage,
                DamageType::FIREWORKS,
                Some(rocket_pos),
                Some(self),
                owner.as_deref(),
            );
        }
    }
}

impl EntityBase for FireworkRocketEntity {
    fn hurt_knockback_direction(&self, hurt: &Entity) -> Option<(f64, f64)> {
        super::knockback_away_from(self.get_entity(), hurt)
    }

    fn get_projectile_owner(&self) -> Option<&ProjectileOwner> {
        Some(&self.entity.owner)
    }

    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_int("Life", self.life.load(Ordering::Relaxed) as i32);
        nbt.put_int("LifeTime", self.life_time.load(Ordering::Relaxed) as i32);
        if let Some(item) = self.item().to_nbt() {
            nbt.put_compound("FireworksItem", item);
        }
        nbt.put_bool("ShotAtAngle", self.shot_at_angle.load(Ordering::Relaxed));
        if let Some(uuid) = self.spawning_entity.load() {
            nbt.put_uuid("SpawningEntity", uuid);
        }
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        let ticks = |key: &str| nbt.get_int(key).unwrap_or(0).max(0) as u32;
        self.life.store(ticks("Life"), Ordering::Relaxed);
        self.life_time.store(ticks("LifeTime"), Ordering::Relaxed);
        *self
            .item_stack
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nbt
            .get_compound("FireworksItem")
            .and_then(ItemStack::read_item_stack)
            .unwrap_or_else(|| ItemStack::new(1, &Item::FIREWORK_ROCKET));
        self.set_shot_at_angle(nbt.get_bool("ShotAtAngle").unwrap_or(false));
        self.spawning_entity.store(nbt.get_uuid("SpawningEntity"));
    }

    fn init_data_tracker(&self) {
        let entity = self.get_entity();
        let stack = self.item();
        entity.set_synced_data(
            pumpkin_data::tracked_data::firework_rocket::ID_FIREWORKS_ITEM,
            ItemStackSerializer::from(stack),
        );
        if let Some(attached_id) = self.attached_to_entity {
            entity.set_synced_data(
                pumpkin_data::tracked_data::firework_rocket::ATTACHED_TO_TARGET,
                OptionalInt(Some(attached_id)),
            );
        }
        if self.shot_at_angle.load(Ordering::Relaxed) {
            entity.set_synced_data(
                pumpkin_data::tracked_data::firework_rocket::SHOT_AT_ANGLE,
                true,
            );
        }
    }

    fn tick(&self, caller: &dyn EntityBase, server: &Server) {
        let entity = self.get_entity();
        entity.tick(caller, server);
        if entity.is_removed() {
            return;
        }
        let world = entity.world.load();
        self.entity.owner.tick(entity);
        let hit_result = || {
            get_hit_result_on_move_vector(
                caller,
                |other| {
                    other.can_be_hit_by_projectile()
                        && self.entity.owner.can_hit(&world, other.get_entity())
                },
                ClipBlock::Collider,
            )
        };

        let hit = self.attached_to_entity.map_or_else(
            || {
                let mut velocity = entity.velocity.load();
                if !self.shot_at_angle.load(Ordering::Relaxed) {
                    if !entity.horizontal_collision.load(Ordering::Relaxed) {
                        velocity.x *= 1.15;
                        velocity.z *= 1.15;
                    }
                    velocity.y += 0.04;
                    entity.velocity.store(velocity);
                }
                let hit = hit_result();
                entity.move_entity(caller, velocity);
                entity.tick_block_collisions(caller);
                entity.velocity.store(velocity);
                hit
            },
            |shooter_id| {
                if let Some(shooter) = world.get_entity_by_id(shooter_id) {
                    let shooter = shooter.get_entity();

                    if shooter.is_fall_flying() {
                        let rotation = shooter.rotation().to_f64();
                        // Boost from the client motion, the server doesn't simulate player flight
                        let shooter_vel = shooter.known_movement();

                        let new_shooter_vel =
                            shooter_vel + (rotation * 0.1 + (rotation * 1.5 - shooter_vel) * 0.5);

                        shooter.set_velocity(new_shooter_vel);
                    }
                    entity.set_pos(shooter.pos.load());
                    entity.velocity.store(shooter.velocity.load());
                }
                hit_result()
            },
        );
        if let Some(hit) = hit
            && entity.is_alive()
        {
            hit_target_or_deflect_self(caller, hit, server);
            if entity.is_removed() {
                return;
            }
        }
        update_rotation(entity, false);

        let current_life = self.life.fetch_add(1, Ordering::Relaxed);
        if current_life == 0 && !entity.silent.load(Ordering::Relaxed) {
            world.play_sound_fine(
                Sound::EntityFireworkRocketLaunch,
                SoundCategory::Ambient,
                &entity.pos.load(),
                3.0,
                1.0,
            );
        }
        if current_life + 1 > self.life_time.load(Ordering::Relaxed) {
            self.explode_and_remove(&world);
        }
    }

    fn get_entity(&self) -> &crate::entity::Entity {
        &self.entity.entity
    }

    fn get_living_entity(&self) -> Option<&crate::entity::living::LivingEntity> {
        None
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }

    fn on_hit(&self, hit: ProjectileHit) {
        if matches!(hit, ProjectileHit::Entity { .. }) || self.explosion_count() > 0 {
            self.explode_and_remove(&self.get_entity().world.load());
        }
    }
}
