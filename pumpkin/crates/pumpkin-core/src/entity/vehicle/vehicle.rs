use crossbeam::atomic::AtomicCell;
use std::sync::atomic::{AtomicI32, Ordering};

use crate::entity::player::Player;
use crate::entity::{Entity, EntityBase};
use crate::world::game_event::GameEventContext;
use pumpkin_data::damage::DamageType;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::tracked_data;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_util::math::vector3::Vector3;

/// Position, yaw and pitch.
pub type VehicleLocation = (Vector3<f64>, f32, f32);

pub struct VehicleEntity {
    pub entity: Entity,
    pub hurt_time: AtomicI32,
    pub hurt_dir: AtomicI32,
    pub damage: AtomicCell<f32>,
    /// Where the last tick left it.
    pub last_location: AtomicCell<Option<VehicleLocation>>,
}

impl VehicleEntity {
    pub const fn new(entity: Entity) -> Self {
        Self {
            entity,
            hurt_time: AtomicI32::new(0),
            hurt_dir: AtomicI32::new(1),
            damage: AtomicCell::new(0.0),
            last_location: AtomicCell::new(None),
        }
    }

    /// Vanilla `AbstractMinecart`/`AbstractBoat.tick` start: wobble fades.
    pub fn tick(&self) {
        let hurt_time = self.get_hurt_time();
        if hurt_time > 0 {
            self.set_hurt_time(hurt_time - 1);
        }
        let damage = self.get_damage();
        if damage > 0.0 {
            self.set_damage(damage - 1.0);
        }
    }

    /// Tells plugins about this tick, and about the move since `from`.
    pub fn fire_moved(&self, from: Option<VehicleLocation>) {
        let entity = &self.entity;
        let world = entity.world.load();
        world.plugin_event(|| {
            crate::plugin::api::events::vehicle::vehicle_update::VehicleUpdateEvent::new(
                entity.entity_id,
            )
        });
        let to = self.location();
        if let Some(from) = from.filter(|from| *from != to) {
            world.plugin_event(|| {
                crate::plugin::api::events::vehicle::vehicle_move::VehicleMoveEvent {
                    vehicle_id: entity.entity_id,
                    from_position: from.0,
                    from_yaw: from.1,
                    from_pitch: from.2,
                    to_position: to.0,
                    to_yaw: to.1,
                    to_pitch: to.2,
                    cancelled: false,
                }
            });
        }
        self.last_location.store(Some(self.location()));
    }

    pub fn location(&self) -> VehicleLocation {
        let entity = &self.entity;
        (entity.pos.load(), entity.yaw.load(), entity.pitch.load())
    }

    /// Fires `VehicleEntityCollisionEvent`, `false` when a plugin cancelled the push.
    pub fn collision_allowed(&self, other: &Entity) -> bool {
        !self.entity.world.load().cancelled_by_plugin(|| {
            crate::plugin::api::events::vehicle::vehicle_entity_collision::VehicleEntityCollisionEvent::new(
                self.entity.entity_id,
                other.entity_id,
            )
        })
    }

    pub fn set_damage(&self, damage: f32) {
        self.damage.store(damage);
        self.entity
            .set_synced_data(tracked_data::boat::ID_DAMAGE, damage);
    }

    pub fn get_damage(&self) -> f32 {
        self.damage.load()
    }

    pub fn set_hurt_time(&self, hurt_time: i32) {
        self.hurt_time.store(hurt_time, Ordering::Relaxed);
        self.entity
            .set_synced_data(tracked_data::boat::ID_HURT, VarInt(hurt_time));
    }

    pub fn get_hurt_time(&self) -> i32 {
        self.hurt_time.load(Ordering::Relaxed)
    }

    pub fn set_hurt_dir(&self, hurt_dir: i32) {
        self.hurt_dir.store(hurt_dir, Ordering::Relaxed);
        self.entity
            .set_synced_data(tracked_data::boat::ID_HURTDIR, VarInt(hurt_dir));
    }

    pub fn get_hurt_dir(&self) -> i32 {
        self.hurt_dir.load(Ordering::Relaxed)
    }

    /// Vanilla `hurtServer`/`activateMinecart` wobble: flips the side, restarts the shake.
    pub fn wobble(&self, damage: f32) {
        self.set_hurt_dir(-self.get_hurt_dir());
        self.set_hurt_time(10);
        self.set_damage(damage);
        self.entity.mark_hurt();
    }

    /// Vanilla `Entity.kill`: removes the vehicle and lets listeners know it died.
    pub fn kill(&self) {
        self.entity
            .remove_with_cause(crate::entity::EntityRemoveCause::Death);
        self.entity.world.load().emit_game_event_with_context(
            GameEvent::EntityDie.name(),
            self.entity.pos.load(),
            &GameEventContext {
                source_entity: Some(&self.entity),
            },
        );
    }

    pub fn kill_and_drop_self(&self) {
        self.kill();
        let world = self.entity.world.load();
        let entity_drops = world.level_info.load().game_rules.entity_drops;

        if entity_drops {
            let resource_name = self.entity.entity_type.resource_name;
            let key = format!("minecraft:entities/{resource_name}");
            if let Some(loot_table) = pumpkin_data::loot_table::get_loot_table(&key) {
                let pos = self.entity.block_pos.load();
                let seed: i64 = rand::random();
                for stack in crate::world::loot::generate_loot_with_context(
                    loot_table,
                    seed,
                    &crate::world::loot::LootContextParameters {
                        world: Some(&world),
                        ..Default::default()
                    },
                ) {
                    world.drop_stack(&pos, stack);
                }
            }
        }
    }

    pub fn damage_with_context(
        &self,
        amount: f32,
        damage_type: DamageType,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> bool {
        if !self.entity.is_alive() {
            return true;
        }
        if self.entity.is_invulnerable_to(&damage_type, cause) {
            return false;
        }
        let Some(amount) = self.damage_after_event(amount, damage_type, source, cause) else {
            return false;
        };
        let destroys = self.hurt(amount, cause, false);
        if destroys || creative_attacker(cause) {
            if !self.destroy_event_allows(damage_type, source, cause) {
                return true;
            }
            if destroys {
                self.kill_and_drop_self();
            } else {
                self.entity
                    .remove_with_cause(crate::entity::EntityRemoveCause::Death);
            }
        }
        true
    }

    /// Fires `VehicleDamageEvent` and returns the damage, `None` when a plugin cancelled the hit.
    pub fn damage_after_event(
        &self,
        amount: f32,
        damage_type: DamageType,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> Option<f32> {
        let event = self.entity.world.load().plugin_event(|| {
            crate::plugin::api::events::vehicle::vehicle_damage::VehicleDamageEvent {
                vehicle_id: self.entity.entity_id,
                damage_type,
                direct_id: source.map(|source| source.get_entity().entity_id),
                attacker_id: cause.map(|cause| cause.get_entity().entity_id),
                damage: amount,
                cancelled: false,
            }
        });
        match event {
            Some(event) if event.cancelled => None,
            Some(event) => Some(event.damage),
            None => Some(amount),
        }
    }

    /// Fires `VehicleDestroyEvent`, `false` when a plugin kept the vehicle.
    pub fn destroy_event_allows(
        &self,
        damage_type: DamageType,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> bool {
        let allowed = !self.entity.world.load().cancelled_by_plugin(|| {
            crate::plugin::api::events::vehicle::vehicle_destroy::VehicleDestroyEvent {
                vehicle_id: self.entity.entity_id,
                damage_type,
                direct_id: source.map(|source| source.get_entity().entity_id),
                attacker_id: cause.map(|cause| cause.get_entity().entity_id),
                cancelled: false,
            }
        });
        if !allowed {
            // As on Paper, the next hit can destroy it.
            self.set_damage(40.0);
        }
        allowed
    }

    /// Vanilla `VehicleEntity.hurtServer` after the invulnerability check: the wobble, then
    /// `true` when the hit destroys the vehicle. A creative attacker that doesn't destroy it
    /// discards it instead.
    // TODO: vanilla `ignoreExplosion` spares vehicles from mob explosions without
    // `mobGriefing`; `is_immune_to_explosion` doesn't get the explosion yet.
    pub fn hurt(
        &self,
        amount: f32,
        cause: Option<&dyn EntityBase>,
        should_source_destroy: bool,
    ) -> bool {
        let damage = self.apply_damage_wobble(amount, cause);
        should_source_destroy || (!creative_attacker(cause) && damage > 40.0)
    }

    /// Vanilla `VehicleEntity.hurtServer` wobble without destroying the vehicle.
    fn apply_damage_wobble(&self, amount: f32, cause: Option<&dyn EntityBase>) -> f32 {
        let new_strength = self.get_damage() + amount * 10.0;
        self.wobble(new_strength);
        self.entity.world.load().emit_game_event_with_context(
            GameEvent::EntityDamage.name(),
            self.entity.pos.load(),
            &GameEventContext {
                source_entity: cause,
            },
        );
        new_strength
    }
}

/// Vanilla `source.getEntity() instanceof Player player && player.getAbilities().instabuild`.
pub fn creative_attacker(cause: Option<&dyn EntityBase>) -> bool {
    cause
        .and_then(EntityBase::get_player)
        .is_some_and(Player::is_creative)
}
