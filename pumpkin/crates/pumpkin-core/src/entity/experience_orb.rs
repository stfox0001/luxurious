use core::f32;
use std::sync::{
    Arc,
    atomic::{AtomicI32, Ordering},
};

use pumpkin_data::{damage::DamageType, entity::EntityType};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::{
    boundingbox::BoundingBox,
    vector3::{Axis, Vector3},
};

use crate::plugin::api::events::player::{
    exp_change::PlayerExpChangeEvent, player_exp_cooldown_change::PlayerExpCooldownChangeEvent,
    player_pickup_experience::PlayerPickupExperienceEvent,
};
use crate::{
    block::blocks::bubble_column::SURFACE_UPWARD_ACCELERATION,
    server::Server,
    world::{
        World,
        entity_islands::{self, AuditedReach},
    },
};

use super::{Entity, EntityBase, living::LivingEntity, player::Player, weak_slot::WeakSlot};

pub struct ExperienceOrbEntity {
    entity: Entity,
    amount: AtomicI32,
    /// How often `amount` can still be taken.
    count: AtomicI32,
    health: AtomicI32,
    orb_age: AtomicI32,
    following_player: WeakSlot<Player>,
}

impl ExperienceOrbEntity {
    const AIR_DRAG: f32 = 0.98;
    const DEFAULT_HEALTH: i32 = 5;

    pub fn new(entity: Entity, amount: u32) -> Self {
        entity.yaw.store(rand::random::<f32>() * 360.0);
        Self {
            entity,
            amount: AtomicI32::new(i32::try_from(amount).unwrap_or(i32::MAX)),
            count: AtomicI32::new(1),
            health: AtomicI32::new(Self::DEFAULT_HEALTH),
            orb_age: AtomicI32::new(0),
            following_player: WeakSlot::new(),
        }
    }

    pub fn spawn(world: &Arc<World>, position: Vector3<f64>, amount: u32) {
        Self::spawn_with_direction(world, position, Vector3::new(0.0, 0.0, 0.0), amount);
    }

    pub(crate) fn new_with_direction(
        world: &Arc<World>,
        position: Vector3<f64>,
        direction: Vector3<f64>,
        amount: u32,
    ) -> Self {
        let entity = Entity::new(world.clone(), position, &EntityType::EXPERIENCE_ORB);
        let orb = Self::new(entity, amount);
        let mut velocity = Vector3::new(
            (rand::random::<f64>() * 0.2 - 0.1) * 2.0,
            rand::random::<f64>() * 0.2 * 2.0,
            (rand::random::<f64>() * 0.2 - 0.1) * 2.0,
        );
        if direction.length_squared() > 0.0 && direction.dot(&velocity) < 0.0 {
            velocity = velocity.multiply(-1.0, -1.0, -1.0);
        }
        let size = orb.entity.bounding_box.load().get_average_side_length();
        let offset = direction.normalize() * (size * 0.5);
        orb.entity.set_pos(position.add(&offset));
        orb.entity.set_velocity(velocity);
        if !world.is_space_empty(orb.entity.bounding_box.load()) {
            orb.unstuck_if_possible(size);
        }
        orb
    }

    fn unstuck_if_possible(&self, max_distance: f64) {
        let bounding_box = self.entity.bounding_box.load();
        let size = bounding_box.max - bounding_box.min;
        let center = (bounding_box.min + bounding_box.max) * 0.5;
        let half_distance = Vector3::new(max_distance, max_distance, max_distance) * 0.5;
        let allowed_centers = BoundingBox {
            min: center - half_distance,
            max: center + half_distance,
        };
        let world = self.entity.world.load();
        let (mut collisions, _) =
            world.get_block_collisions(allowed_centers.expand(size.x, size.y, size.z), self);
        {
            let border = world
                .worldborder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            collisions.retain(|shape| border.is_within_bounds_aabb(shape));
        };
        let expanded_collisions = collisions
            .into_iter()
            .map(|shape| shape.expand(size.x * 0.5, size.y * 0.5, size.z * 0.5));
        if let Some(position) = closest_free_center(allowed_centers, center, expanded_collisions) {
            self.entity
                .set_pos(position.add_raw(0.0, -size.y * 0.5, 0.0));
        }
    }

    pub fn spawn_with_direction(
        world: &Arc<World>,
        position: Vector3<f64>,
        direction: Vector3<f64>,
        amount: u32,
    ) {
        let mut amount = amount;
        while amount > 0 {
            let i = Self::round_to_orb_size(amount);
            amount -= i;
            if Self::try_merge_to_existing(world, position, i) {
                continue;
            }
            let orb = Arc::new(Self::new_with_direction(world, position, direction, i));
            world.spawn_entity(orb);
        }
    }

    /// Vanilla `ExperienceOrb.tryMergeToExisting`: a random id class (`nextInt(40)`), and the
    /// first orb in section order in a 1x1x1 box around `position` of that class and value takes
    /// one more count.
    fn try_merge_to_existing(world: &World, position: Vector3<f64>, value: u32) -> bool {
        let id = rand::random_range(0..40);
        let value = i32::try_from(value).unwrap_or(i32::MAX);
        let area = BoundingBox::of_size(position, 1.0, 1.0, 1.0);
        let first = world
            .get_entities_of_type_at_box(&area, |kind| kind == &EntityType::EXPERIENCE_ORB)
            .into_iter()
            .find(|orb| {
                orb.cast_any()
                    .downcast_ref::<Self>()
                    .is_some_and(|orb| orb.can_merge_with(id, value))
            });
        let Some(first) = first else {
            return false;
        };
        let Some(orb) = first.cast_any().downcast_ref::<Self>() else {
            return false;
        };
        orb.count.fetch_add(1, Ordering::Relaxed);
        orb.orb_age.store(0, Ordering::Relaxed);
        true
    }

    /// Vanilla static `canMerge(orb, id, value)`.
    fn can_merge_with(&self, id: i32, value: i32) -> bool {
        !self.entity.is_removed()
            && self.entity.entity_id.wrapping_sub(id) % 40 == 0
            && self.amount.load(Ordering::Relaxed) == value
    }

    /// Vanilla `scanForMerges` (every 20 ticks): every orb in the box grown by 0.5 with this
    /// orb's id class and value, in section order, merges into this one.
    fn scan_for_merges(&self) {
        let entity = &self.entity;
        let area = entity.bounding_box.load().expand_all(0.5);
        let id = entity.entity_id;
        let value = self.amount.load(Ordering::Relaxed);
        let others = entity
            .world
            .load()
            .get_entities_of_type_at_box(&area, |kind| kind == &EntityType::EXPERIENCE_ORB);
        for other in others {
            let Some(orb) = other.cast_any().downcast_ref::<Self>() else {
                continue;
            };
            if orb.entity.entity_id == id || !orb.can_merge_with(id, value) {
                continue;
            }
            // `merge`: the counts add up, the younger age stays, the other orb goes.
            self.count
                .fetch_add(orb.count.load(Ordering::Relaxed), Ordering::Relaxed);
            self.orb_age
                .fetch_min(orb.orb_age.load(Ordering::Relaxed), Ordering::Relaxed);
            orb.entity.remove();
        }
    }

    /// Vanilla `ExperienceOrb.followNearbyPlayer`
    /// accelerate towards a player within 8 blocks.
    fn follow_nearby_player(&self) {
        let entity = &self.entity;
        let pos = entity.pos.load();
        let lost = self.following_player.get().is_none_or(|player| {
            player.is_spectator()
                || player.get_entity().pos.load().squared_distance_to_vec(&pos) > 64.0
        });
        if lost {
            // `getNearestPlayer(this, 8.0)` (no spectators, strictly within 8), and a dying
            // nearest player is rejected afterwards: the orb follows nobody then.
            let nearest = entity
                .world
                .load()
                .nearest_player_within(pos, 8.0, |player| !player.is_spectator())
                .filter(|player| {
                    !player.is_spectator() && !player.living_entity.is_dead_or_dying()
                });
            match nearest {
                Some(player) => self.following_player.set(&player),
                None => self.following_player.clear(),
            }
        }
        let Some(player) = self.following_player.get() else {
            return;
        };

        let target = player.get_entity();
        let target_pos = target
            .pos
            .load()
            .add_raw(0.0, target.get_eye_height() / 2.0, 0.0);
        let delta = target_pos.sub(&pos);
        let power = 1.0 - delta.length() / 8.0;
        entity
            .velocity
            .store(entity.velocity.load() + delta.normalize() * (power * power * 0.1));
        entity.velocity_dirty.store(true, Ordering::SeqCst);
    }

    const fn round_to_orb_size(value: u32) -> u32 {
        if value >= 2477 {
            2477
        } else if value >= 1237 {
            1237
        } else if value >= 617 {
            617
        } else if value >= 307 {
            307
        } else if value >= 149 {
            149
        } else if value >= 73 {
            73
        } else if value >= 37 {
            37
        } else if value >= 17 {
            17
        } else if value >= 7 {
            7
        } else if value >= 3 {
            3
        } else {
            1
        }
    }
}

fn closest_free_center(
    allowed_centers: BoundingBox,
    center: Vector3<f64>,
    collisions: impl Iterator<Item = BoundingBox>,
) -> Option<Vector3<f64>> {
    // Subtract expanded collision boxes, matching vanilla's ONLY_FIRST shape operation.
    let mut free_boxes = vec![allowed_centers];
    for collision in collisions {
        let mut remaining = Vec::new();
        for mut free in free_boxes {
            if !free.intersects(&collision) {
                remaining.push(free);
                continue;
            }
            for axis in [Axis::X, Axis::Y, Axis::Z] {
                if free.min.get_axis(axis) < collision.min.get_axis(axis) {
                    let mut piece = free;
                    piece.max.set_axis(axis, collision.min.get_axis(axis));
                    remaining.push(piece);
                    free.min.set_axis(axis, collision.min.get_axis(axis));
                }
                if free.max.get_axis(axis) > collision.max.get_axis(axis) {
                    let mut piece = free;
                    piece.min.set_axis(axis, collision.max.get_axis(axis));
                    remaining.push(piece);
                    free.max.set_axis(axis, collision.max.get_axis(axis));
                }
            }
        }
        free_boxes = remaining;
    }
    free_boxes
        .into_iter()
        .map(|free| {
            Vector3::new(
                center.x.clamp(free.min.x, free.max.x),
                center.y.clamp(free.min.y, free.max.y),
                center.z.clamp(free.min.z, free.max.z),
            )
        })
        .min_by(|a, b| {
            a.squared_distance_to_vec(&center)
                .total_cmp(&b.squared_distance_to_vec(&center))
        })
}

/// Vanilla `ExperienceOrb.setUnderwaterMovement`: orbs rise slowly in water.
fn underwater_movement(velocity: Vector3<f64>) -> Vector3<f64> {
    let drag = f64::from(0.99f32);
    Vector3::new(
        velocity.x * drag,
        (velocity.y + f64::from(5.0e-4f32)).min(f64::from(0.06f32)),
        velocity.z * drag,
    )
}

impl EntityBase for ExperienceOrbEntity {
    /// Vanilla `ExperienceOrb.doWaterSplashEffect` does nothing.
    fn do_water_splash_effect(&self, _caller: &dyn EntityBase) {}

    fn audited_reach(&self) -> Option<AuditedReach> {
        let entity = &self.entity;
        let world = entity.world.load();
        let fluid_push = super::max_fluid_push_speed(world.dimension.fast_lava);
        let velocity = entity.velocity.load();
        let mut reach = AuditedReach {
            bounding_box: entity.bounding_box.load(),
            motion: (
                velocity.x.hypot(velocity.z) + fluid_push,
                velocity.y.abs() + self.get_gravity() + SURFACE_UPWARD_ACCELERATION + fluid_push,
            ),
            // `scanForMerges`: the orbs in the box grown by 0.5.
            entities: 0.5,
            // `followNearbyPlayer`: the nearest player strictly within 8 blocks, kept while it
            // stays within 8 (its health and position are read).
            players: 8.0,
            block_reads: 1.0,
            route: None,
            changes_blocks: false,
            tight_mob_contact: false,
            global: false,
            links: entity_islands::links_of(self),
        };
        reach.scan_contact_blocks(&world);
        Some(reach)
    }

    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_short("Health", self.health.load(Ordering::Relaxed) as i16);
        nbt.put_short("Age", self.orb_age.load(Ordering::Relaxed) as i16);
        nbt.put_int("Value", self.amount.load(Ordering::Relaxed));
        nbt.put_int("Count", self.count.load(Ordering::Relaxed));
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        self.health.store(
            nbt.get_short("Health")
                .map_or(Self::DEFAULT_HEALTH, i32::from),
            Ordering::Relaxed,
        );
        self.orb_age
            .store(nbt.get_numeric_int("Age").unwrap_or(0), Ordering::Relaxed);
        self.amount
            .store(nbt.get_numeric_int("Value").unwrap_or(0), Ordering::Relaxed);
        let count = nbt.get_numeric_int("Count").filter(|count| *count > 0);
        self.count.store(count.unwrap_or(1), Ordering::Relaxed);
    }

    fn tick(&self, caller: &dyn EntityBase, server: &Server) {
        let entity = &self.entity;
        entity.tick(caller, server);
        let bounding_box = entity.bounding_box.load();

        let original_velo = entity.velocity.load();

        let mut velo = original_velo;

        let no_physics = !self
            .entity
            .world
            .load()
            .is_space_empty(bounding_box.expand(-1.0e-7, -1.0e-7, -1.0e-7));
        self.entity.no_physics.store(no_physics, Ordering::Relaxed);
        if entity.is_submerged_in_water() {
            velo = underwater_movement(velo);
        } else if !no_physics {
            velo.y -= self.get_gravity();
        }

        entity.velocity.store(velo);
        if entity.tick_count.load(Ordering::Relaxed) % 20 == 1 {
            self.scan_for_merges();
        }
        self.follow_nearby_player();
        let velo = entity.velocity.load();

        entity.move_entity(caller, velo);

        entity.tick_block_collisions(caller);

        let on_ground = entity.on_ground.load(Ordering::Relaxed);
        let mut friction = Self::AIR_DRAG;
        if on_ground {
            let pos = entity.get_pos_with_y_offset(f64::from(0.999_999f32)).0;
            let block = entity.world.load().get_block(&pos);
            friction *= block.slipperiness;
        }
        let mut velocity = entity.velocity.load() * f64::from(friction);
        if on_ground && velo.y < -self.get_gravity() {
            velocity.y = -velo.y * 0.4;
        }
        entity.velocity.store(velocity);

        let age = self.orb_age.fetch_add(1, Ordering::Relaxed);
        if age >= 6000 {
            entity.remove_with_cause(crate::entity::EntityRemoveCause::Despawn);
        }
    }

    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn receives_player_touch(&self) -> bool {
        true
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
        if self.entity.is_invulnerable_to(&damage_type, cause) {
            return false;
        }

        let Some(damage) =
            crate::plugin::api::events::entity::entity_damage::EntityDamageEvent::ask(
                &self.entity,
                amount,
                damage_type,
                position,
                source,
                cause,
            )
        else {
            return false;
        };
        if !damage.is_finite() || damage <= 0.0 {
            return false;
        }

        self.entity.velocity_dirty.store(true, Ordering::Relaxed);
        let mut health = self.health.load(Ordering::Relaxed);
        loop {
            let remaining = (health as f32 - damage) as i32;
            match self.health.compare_exchange_weak(
                health,
                remaining,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    if remaining <= 0 {
                        self.entity
                            .remove_with_cause(crate::entity::EntityRemoveCause::Death);
                    }
                    return true;
                }
                Err(current) => health = current,
            }
        }
    }

    fn on_player_collision(&self, player: &Arc<Player>) {
        let ready = player
            .experience_pick_up_delay
            .try_lock()
            .is_ok_and(|delay| *delay == 0);
        let world = player.world();
        if !ready
            || world.cancelled_by_plugin(|| PlayerPickupExperienceEvent {
                player: player.clone(),
                orb_id: self.entity.entity_id,
                cancelled: false,
            })
        {
            return;
        }
        let cooldown = world
            .plugin_event(|| PlayerExpCooldownChangeEvent {
                player: player.clone(),
                new_cooldown: 2,
                reason: "PICKUP_ORB",
            })
            .map_or(2, |event| event.new_cooldown);
        if let Ok(mut delay) = player.experience_pick_up_delay.lock() {
            *delay = cooldown.max(0).cast_unsigned();
        }

        player.living_entity.send_pickup_animation(&self.entity, 1);
        let amount = self.amount.load(Ordering::Relaxed);
        let remaining = player.apply_mending_from_xp(&self.entity, amount);
        if remaining > 0 {
            let remaining = world
                .plugin_event(|| PlayerExpChangeEvent {
                    player: player.clone(),
                    orb_id: Some(self.entity.entity_id),
                    amount: remaining,
                })
                .map_or(remaining, |event| event.amount);
            player.add_experience_points(remaining);
        }
        if self.count.fetch_sub(1, Ordering::Relaxed) <= 1 {
            self.entity
                .remove_with_cause(crate::entity::EntityRemoveCause::Pickup);
        }
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }
    fn get_gravity(&self) -> f64 {
        0.03
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_orb_under_water_rises_up_to_a_limit() {
        use pumpkin_util::math::vector3::Vector3;
        let mut velocity = Vector3::new(1.0, -0.01, 0.0);
        velocity = super::underwater_movement(velocity);
        assert!(velocity.y > -0.01 && velocity.x < 1.0);
        for _ in 0..200 {
            velocity = super::underwater_movement(velocity);
        }
        assert!((velocity.y - 0.06).abs() < 1.0e-6);
    }

    use super::*;

    /// Vanilla static `canMerge(orb, id, value)`: `(orb.getId() - id) % 40 == 0` (Java `%`,
    /// so a negative difference counts too) and the same value.
    #[tokio::test]
    async fn merge_classes_follow_the_id_modulo_40() {
        let folder = tempfile::tempdir().expect("temp dir");
        let world = crate::entity::ai::test_support::world(&folder);
        let orb = ExperienceOrbEntity::new(
            Entity::from_uuid_with_id(
                45,
                uuid::Uuid::new_v4(),
                world.clone(),
                Vector3::new(0.5, 64.0, 0.5),
                &EntityType::EXPERIENCE_ORB,
            ),
            7,
        );
        assert!(orb.can_merge_with(5, 7));
        assert!(orb.can_merge_with(85, 7));
        assert!(!orb.can_merge_with(6, 7));
        assert!(!orb.can_merge_with(5, 3));
        world.level.shutdown().await;
    }

    #[test]
    fn unstuck_selects_nearest_free_center_and_leaves_enclosed_orbs_in_place() {
        let allowed = BoundingBox {
            min: Vector3::new(0.0, 0.0, 0.0),
            max: Vector3::new(1.0, 1.0, 1.0),
        };
        let center = Vector3::new(0.5, 0.5, 0.5);
        let wall = BoundingBox {
            min: Vector3::new(-1.0, -1.0, -1.0),
            max: Vector3::new(0.75, 2.0, 2.0),
        };
        let floor = BoundingBox {
            min: Vector3::new(-1.0, -1.0, -1.0),
            max: Vector3::new(2.0, 0.625, 2.0),
        };
        assert_eq!(
            closest_free_center(allowed, center, [wall, floor].into_iter()),
            Some(Vector3::new(0.75, 0.625, 0.5))
        );
        assert_eq!(
            closest_free_center(allowed, center, [allowed].into_iter()),
            None
        );
    }
}
