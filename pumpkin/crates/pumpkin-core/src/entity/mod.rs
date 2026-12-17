use crate::block::blocks::bubble_column;
pub use crate::plugin::api::events::entity::entity_remove::EntityRemoveCause;
use crate::plugin::api::events::player::player_teleport::TeleportCause;
use crate::world::scoreboard::Team;
use crate::{
    block::stop_vertical_movement_after_fall,
    entity::{
        ai::brain::memory::codec::{block_pos_from_tag, block_pos_to_tag},
        decoration::leash_knot::LeashKnotEntity,
        item::ItemEntity,
    },
    net::{ClientPlatform, bedrock::BedrockClient, java::JavaClient},
    plugin::api::events::entity::entity_combust::Combuster,
    server::Server,
    world::{
        World,
        portal::{NetherPortal, PortalProcessor, PortalType, SourcePortalInfo, TeleportTransition},
    },
};
use arc_swap::ArcSwap;
use bytes::BufMut;
use crossbeam::atomic::AtomicCell;
use living::LivingEntity;
use player::Player;
use projectile_deflection::ProjectileDeflection;
use pumpkin_data::BlockState;
use pumpkin_data::biome::Biome;
use pumpkin_data::block_properties::blocks_movement;
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::dimension::Dimension;
use pumpkin_data::entity::{EntityAttachments, EntityStatus};
use pumpkin_data::fluid::Fluid;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::packet::CURRENT_MC_VERSION;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::tracked_data;
use pumpkin_data::{Block, BlockDirection};
use pumpkin_data::{
    block_properties::{Facing, HorizontalFacing},
    damage::DamageType,
    entity::{EntityPose, EntityType, MovementEmission},
    game_event::GameEvent,
    sound::{Sound, SoundCategory},
};
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_protocol::bedrock::client::{CAddActor, CSetActorMotion};
use pumpkin_protocol::codec::var_long::VarLong;
use pumpkin_protocol::{
    PositionFlag,
    bedrock::client::set_actor_data::{
        CSetActorData, MetadataValue, PropertySyncData, SyncedActorDataList, entity_data_flag,
        entity_data_key,
    },
    codec::var_int::VarInt,
    codec::var_ulong::VarULong,
    java::client::play::{
        CEntityPositionSync, CEntityVelocity, CPlayerPosition, CSetEntityMetadata, CSetPassengers,
        CSpawnEntity, Metadata, MetadataSerializer,
    },
};
use pumpkin_util::math::vector3::Axis;
use pumpkin_util::math::{
    boundingbox::{BoundingBox, EntityDimensions},
    get_section_cord, pack_degrees,
    position::BlockPos,
    vector2::Vector2,
    vector3::Vector3,
    wrap_degrees,
};
use pumpkin_util::text::TextComponent;
use pumpkin_util::text::hover::HoverEvent;
use pumpkin_util::version::JavaMinecraftVersion;
use std::collections::{BTreeMap, HashSet};
use std::sync::{
    Arc, Weak,
    atomic::{
        AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64,
        Ordering::{self, Relaxed},
    },
};
use uuid::Uuid;

pub mod ageable;
pub mod ai;
pub mod area_effect_cloud;
pub mod attributes;
pub mod boss;
pub mod breath;
pub mod bucketable;
pub mod crackiness;
pub mod custom_sound;
pub mod decoration;
pub mod dismount_helper;
pub mod effect;
pub mod experience_orb;
pub mod falling;
#[cfg(test)]
mod g3_event_tests;
pub mod hunger;
pub mod interaction;
pub mod item;
pub mod item_steerable;
pub mod lightning;
pub mod living;
pub mod marker;
pub mod mob;
pub mod ominous_item_spawner;
pub mod passive;
pub mod player;
pub mod player_weather;
pub mod portal_delay;
pub mod portal_exit;
pub mod projectile;
pub mod projectile_deflection;
pub(crate) mod region_portal;
pub mod shearable;
pub mod spawn_util;
pub mod stamps;
pub mod synched_entity_data;
pub mod tnt;
pub mod r#type;
pub mod vehicle;
pub mod velocity_transfer;
pub mod visibility;
pub mod weak_slot;

pub use lightning::LightningBoltEntity;

pub(crate) mod combat;
pub mod predicate;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DelayedLeash {
    Entity(Uuid),
    Knot(BlockPos),
}

const LEASH_RESTORE_TIMEOUT: i32 = 100;

/// The maximum number of scoreboard tags an entity can carry, matching Vanilla.
pub const MAX_SCOREBOARD_TAGS: usize = 1024;

const MAX_LOADED_MOTION: f64 = 10.0;
const MAX_HORIZONTAL_POSITION: f64 = 3.000_051_2E7;
const MAX_VERTICAL_POSITION: f64 = 2.0E7;

/// Fluid current speeds of `updateFluidHeightAndDoFluidPushing`.
const WATER_PUSH_SPEED: f64 = 0.014;
const FAST_LAVA_PUSH_SPEED: f64 = 0.007;
const LAVA_PUSH_SPEED: f64 = 0.002_333_333;

/// Speed range of `moveTowardsClosestSpace`.
const PUSH_OUT_MIN_SPEED: f64 = 0.1;
const PUSH_OUT_RANDOM_SPEED: f64 = 0.2;
pub(crate) const MAX_PUSH_OUT_SPEED: f64 = PUSH_OUT_MIN_SPEED + PUSH_OUT_RANDOM_SPEED;

#[must_use]
pub(crate) const fn lava_push_speed(fast_lava: bool) -> f64 {
    if fast_lava {
        FAST_LAVA_PUSH_SPEED
    } else {
        LAVA_PUSH_SPEED
    }
}

/// Speed water and lava currents can add together in one tick.
#[must_use]
pub(crate) const fn max_fluid_push_speed(fast_lava: bool) -> f64 {
    WATER_PUSH_SPEED + lava_push_speed(fast_lava)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GearDamage {
    Armor,
    Helmet,
}

/// Returns the [`EntityStatus`] that should be broadcast when the given
/// equipment slot breaks.
#[must_use]
pub const fn hand_equipment_slot(hand: pumpkin_util::Hand) -> EquipmentSlot {
    match hand {
        pumpkin_util::Hand::Right => EquipmentSlot::MAIN_HAND,
        pumpkin_util::Hand::Left => EquipmentSlot::OFF_HAND,
    }
}

#[must_use]
pub const fn equipment_break_status(slot: &EquipmentSlot) -> EntityStatus {
    match slot {
        EquipmentSlot::MainHand(_) => EntityStatus::MainhandBreak,
        EquipmentSlot::OffHand(_) => EntityStatus::OffhandBreak,
        EquipmentSlot::Head(_) => EntityStatus::HeadBreak,
        EquipmentSlot::Chest(_) => EntityStatus::ChestBreak,
        EquipmentSlot::Legs(_) => EntityStatus::LegsBreak,
        EquipmentSlot::Feet(_) => EntityStatus::FeetBreak,
        EquipmentSlot::Body(_) => EntityStatus::BodyBreak,
        EquipmentSlot::Saddle(_) => EntityStatus::SaddleBreak,
    }
}

impl dyn EntityBase + '_ {
    /// Inherent on the trait object so both sides can be `&dyn EntityBase`.
    #[must_use]
    pub fn is_allied_to(&self, other: &dyn EntityBase) -> bool {
        self.get_entity().entity_id == other.get_entity().entity_id
            || self.considers_entity_as_ally(other)
            || other.considers_entity_as_ally(self)
    }

    /// Vanilla `getPassengerRidingPosition`: where this vehicle seats the passenger.
    #[must_use]
    pub fn passenger_riding_position(&self, passenger: &Entity) -> Option<Vector3<f64>> {
        let (index, rider) = self
            .get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .enumerate()
            .find(|(_, rider)| rider.get_entity().entity_id == passenger.entity_id)
            .map(|(index, rider)| (index, rider.clone()))?;
        let seat = self
            .passenger_attachment_point(rider.as_ref(), index)
            .or_else(|| default_passenger_attachment_point(self, index))?;
        Some(self.get_entity().pos.load() + seat)
    }

    #[must_use]
    pub fn do_teams_allow_damage(&self, other: &dyn EntityBase) -> bool {
        let Some(team) = self.get_team_name() else {
            return true;
        };
        other.get_team_name().as_ref() != Some(&team)
            || self
                .get_team()
                .is_some_and(|team| team.is_allow_friendly_fire())
    }
}

/// Maps Java entity types to Bedrock runtime entity identifiers where the naming differs.
#[must_use]
pub const fn entity_type_to_bedrock_identifier(entity_type: &EntityType) -> &'static str {
    if entity_type.id == EntityType::EXPERIENCE_ORB.id {
        "minecraft:xp_orb"
    } else if entity_type.id == EntityType::FISHING_BOBBER.id {
        "minecraft:fishing_hook"
    } else if entity_type.id == EntityType::EVOKER_FANGS.id {
        "minecraft:evocation_fang"
    } else if entity_type.id == EntityType::TRIDENT.id {
        "minecraft:thrown_trident"
    } else if entity_type.id == EntityType::FIREWORK_ROCKET.id {
        "minecraft:fireworks_rocket"
    } else if entity_type.id == EntityType::EYE_OF_ENDER.id {
        "minecraft:eye_of_ender_signal"
    } else if entity_type.id == EntityType::ZOMBIE_VILLAGER.id {
        "minecraft:zombie_villager_v2"
    } else {
        entity_type.resource_name
    }
}

/// Vanilla `Entity.push`.
pub(crate) fn push_apart<T: EntityBase + ?Sized>(this: &T, entity: &dyn EntityBase) {
    push_apart_with(this, entity, || this.is_pushable(), || entity.is_pushable());
}

/// [`push_apart`] with the two `isPushable` answers supplied by the caller, evaluated at the
/// same points (`push_check_reuse` passes answers it already knows).
pub(crate) fn push_apart_with<T: EntityBase + ?Sized>(
    this: &T,
    entity: &dyn EntityBase,
    this_pushable: impl FnOnce() -> bool,
    entity_pushable: impl FnOnce() -> bool,
) {
    // Vanilla `LivingEntity.push`: sleeping entities neither push nor get pushed here.
    if this.get_living_entity().is_some() && this.get_entity().pose.load() == EntityPose::Sleeping {
        return;
    }

    let this_entity = this.get_entity();
    let other_entity = entity.get_entity();

    if this_entity.no_physics.load(Ordering::Relaxed)
        || other_entity.no_physics.load(Ordering::Relaxed)
    {
        return;
    }

    if this.is_passenger_of_same_vehicle(entity) {
        return;
    }

    let Some(push) = velocity_transfer::entity_push(
        &velocity_transfer::Motion::of(this_entity),
        &velocity_transfer::Motion::of(other_entity),
    ) else {
        return;
    };

    if !this_entity.has_passengers() && this_pushable() {
        this_entity.push_by(push * -1.0);
    }

    // A Java client runs only the other side's `pushEntities` on its player, so
    // the pusher's own half stays off the Bedrock impulse
    if !other_entity.has_passengers() && entity_pushable() {
        other_entity.push_back_by(push);
    }
}

pub trait EntityBase: Send + Sync + std::any::Any {
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        self.get_entity().write_nbt(nbt);
        if let Some(living) = self.get_living_entity() {
            living.write_living_nbt(nbt);
        }
        if let Some(owner) = self.get_projectile_owner() {
            owner.write_nbt(nbt);
        }
        self.write_custom_nbt(nbt);
        self.get_entity().write_passengers(nbt);
    }

    fn write_custom_nbt(&self, _nbt: &mut NbtCompound) {}

    fn get_max_air_supply(&self) -> i32 {
        self.get_mob()
            .map_or(breath::MAX_AIR, mob::Mob::mob_max_air_supply)
    }

    fn increase_air_supply(&self, current: i32) -> i32 {
        self.get_mob().map_or_else(
            || {
                current
                    .wrapping_add(breath::AIR_RECOVERY_RATE)
                    .min(self.get_max_air_supply())
            },
            |mob| mob.mob_increase_air_supply(current),
        )
    }

    fn read_nbt_non_mut(&self, nbt: &NbtCompound) {
        self.get_entity()
            .read_nbt_with_max_air_supply(nbt, self.get_max_air_supply());
        if let Some(living) = self.get_living_entity() {
            living.read_living_nbt_non_mut(nbt);
        }
        if let Some(owner) = self.get_projectile_owner() {
            owner.read_nbt(nbt);
        }
        self.read_custom_nbt(nbt);
    }

    fn read_custom_nbt(&self, _nbt: &NbtCompound) {}

    /// Explicit removal of top-level keys, since a missing key on read keeps the field.
    fn remove_nbt(&self, removed: &[Box<str>]) {
        if let Some(owner) = self.get_projectile_owner() {
            owner.remove_nbt(removed);
        }
        self.remove_custom_nbt(removed);
    }

    fn remove_custom_nbt(&self, _removed: &[Box<str>]) {}
    /// Called every tick for this entity.
    ///
    /// The `caller` parameter is a reference to the entity that initiated the tick.
    /// This can be the same entity the method is being called on (`self`),
    /// but in some scenarios (e.g., interactions or events), it might be a different entity.
    ///
    /// The `server` parameter provides access to the game server instance.
    fn tick(&self, caller: &dyn EntityBase, server: &Server) {
        if let Some(living) = self.get_living_entity() {
            living.tick(caller, server);
        } else {
            self.get_entity().tick(caller, server);
        }
    }

    #[must_use]
    fn resolve_dynamic_raw_id(
        &self,
        registry: &str,
        name: &str,
        static_fallback: impl FnOnce(&str) -> Option<u32>,
    ) -> Option<u32>
    where
        Self: Sized,
    {
        self.get_entity()
            .resolve_dynamic_raw_id(registry, name, static_fallback)
    }

    #[must_use]
    fn resolve_dynamic_entry_id(
        &self,
        registry: &str,
        raw_id: u32,
        static_fallback: impl FnOnce(u32) -> String,
    ) -> String
    where
        Self: Sized,
    {
        self.get_entity()
            .resolve_dynamic_entry_id(registry, raw_id, static_fallback)
    }

    fn as_any(&self) -> &dyn std::any::Any
    where
        Self: Sized,
    {
        self
    }

    fn get_item_steerable(&self) -> Option<&dyn crate::entity::item_steerable::ItemSteerable> {
        None
    }

    /// Who shot or threw this, for projectiles.
    fn get_projectile_owner(&self) -> Option<&projectile::owner::ProjectileOwner> {
        None
    }

    /// The item a potion, arrow or trident is made from.
    fn get_projectile_item(&self) -> Option<ItemStack> {
        None
    }

    /// Vanilla `Projectile.getOwner`.
    fn get_owner_entity(&self) -> Option<Arc<dyn EntityBase>> {
        self.get_projectile_owner()?
            .get(&self.get_entity().world.load())
    }

    fn get_eye_pos(&self) -> Vector3<f64> {
        self.get_entity().get_eye_pos()
    }

    fn get_looking_vector(&self) -> Vector3<f64> {
        let entity = self.get_entity();
        Vector3::from_yaw_pitch(entity.yaw.load(), entity.pitch.load())
    }

    fn get_component(
        &self,
        _component: pumpkin_data::data_component::DataComponent,
    ) -> Option<Box<dyn pumpkin_data::data_component_impl::DataComponentImpl>> {
        None
    }

    fn init_data_tracker(&self) {
        let entity = self.get_entity();

        // If the internal age is negative, it's a baby
        let is_baby = entity.age.load(Ordering::Relaxed) < 0;

        if is_baby {
            let mut bedrock_meta = SyncedActorDataList::new();
            bedrock_meta.set_flag(entity_data_key::FLAGS, entity_data_flag::BABY as u8, true);
            entity.set_synced_data(tracked_data::ageable_mob::DATA_BABY_ID, true);
            entity.send_bedrock_actor_data(&bedrock_meta);
        }
    }
    fn set_variant_name(&self, _name: &str) {}
    fn apply_implicit_component(
        &self,
        _component: pumpkin_data::data_component::DataComponent,
        _value: &str,
    ) {
    }
    fn set_sound_variant_name(&self, _name: &str) {}

    /// The entity that arrives on the other side of a portal, if this one stays behind and is removed.
    fn portal_copy(&self) -> Option<Arc<dyn EntityBase>> {
        None
    }

    fn teleport(
        &self,
        position: Vector3<f64>,
        yaw: Option<f32>,
        pitch: Option<f32>,
        world: Arc<World>,
    ) {
        let entity = self.get_entity();
        if Arc::ptr_eq(&entity.world.load(), &world) {
            entity.teleport(position, yaw, pitch, &world);
        } else {
            entity.change_world(position, yaw, pitch, &world);
        }
    }

    /// Asks plugins, dismounts, then teleports to the destination they left. Returns whether the
    /// entity was teleported; `teleport` itself does not ask.
    fn teleport_with_cause(
        &self,
        position: Vector3<f64>,
        yaw: Option<f32>,
        pitch: Option<f32>,
        world: Arc<World>,
        _cause: TeleportCause,
    ) -> bool {
        let entity = self.get_entity();
        let mut event =
            crate::plugin::api::events::entity::entity_teleport::EntityTeleportEvent::new(
                entity.entity_id,
                entity.pos.load(),
                position,
            );
        if let Some(server) = entity.world.load().server.upgrade() {
            event = server.plugin_manager.fire_blocking(&server, event);
        }
        if event.cancelled {
            return false;
        }
        if let Some(vehicle) = entity.get_vehicle() {
            vehicle
                .get_entity()
                .remove_passenger_before_teleport(entity.entity_id);
        }
        self.teleport(event.to_position, yaw, pitch, world);
        true
    }

    fn is_pushed_by_fluids(&self) -> bool {
        true
    }

    /// Whether the entity is immune from explosion knockback and damage
    fn is_immune_to_explosion(&self) -> bool {
        false
    }

    fn get_gravity(&self) -> f64 {
        0.0
    }

    /// Extra metadata to accompany this entity when spawned for Bedrock clients (e.g. falling block variant, TNT fuse).
    fn entity_bedrock_spawn_metadata(&self) -> Option<SyncedActorDataList> {
        None
    }

    /// Bedrock network Y above the feet. Endstone `getBaseOffset`.
    fn bedrock_y_offset(&self) -> f64 {
        0.0
    }

    fn bedrock_pos(&self) -> Vector3<f64> {
        self.get_entity()
            .pos
            .load()
            .add_raw(0.0, self.bedrock_y_offset(), 0.0)
    }

    /// Feet position of a Bedrock network position
    fn feet_from_bedrock_pos(&self, bedrock_pos: Vector3<f64>) -> Vector3<f64> {
        bedrock_pos.add_raw(0.0, -self.bedrock_y_offset(), 0.0)
    }

    /// What this entity can touch next tick; `None` means a conservative reach.
    fn audited_reach(&self) -> Option<crate::world::entity_islands::AuditedReach> {
        self.get_mob()
            .and_then(|mob| mob.get_mob_entity().audited_reach(mob))
    }

    fn get_mob(&self) -> Option<&dyn mob::Mob> {
        None
    }

    fn has_container_inventory(&self) -> bool {
        false
    }

    fn get_container_inventory(&self) -> Option<Arc<dyn pumpkin_inventory::Inventory>> {
        None
    }

    /// Players are tracked by profile name, every other entity by its UUID.
    fn get_scoreboard_name(&self) -> String {
        self.get_player().map_or_else(
            || self.get_entity().entity_uuid.to_string(),
            |player| player.gameprofile.name.clone(),
        )
    }

    fn get_team(&self) -> Option<crate::world::scoreboard::Team> {
        if let Some(player) = self.get_player() {
            return player.get_team();
        }
        let world = self.get_entity().world.load();
        let scoreboard = world
            .scoreboard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if scoreboard.get_teams().is_empty() {
            return None;
        }
        scoreboard
            .get_entity_team(&self.get_scoreboard_name())
            .cloned()
    }

    /// The team name alone, which is all the ally checks need. Worth having because
    /// they run once per candidate of every target search, and a `Team` is expensive
    /// to clone.
    fn get_team_name(&self) -> Option<String> {
        if let Some(player) = self.get_player() {
            return player.get_team_name();
        }
        let world = self.get_entity().world.load();
        let scoreboard = world
            .scoreboard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if scoreboard.get_teams().is_empty() {
            return None;
        }
        scoreboard
            .get_entity_team(&self.get_scoreboard_name())
            .map(|team| team.name.clone())
    }

    fn considers_entity_as_ally(&self, other: &dyn EntityBase) -> bool {
        if let Some(considered) = self
            .get_mob()
            .and_then(|mob| mob.mob_considers_entity_as_ally(other, None))
        {
            return considered;
        }
        if let Some(tamable) = self.get_mob().and_then(mob::Mob::as_tamable)
            && let Some(considered) = tamable.tamable_considers_entity_as_ally(other)
        {
            return considered;
        }
        self.is_on_same_team(other) || mob::raider::are_illager_friends(self.get_entity(), other)
    }

    fn is_on_same_team(&self, other: &dyn EntityBase) -> bool {
        let Some(team) = self.get_team_name() else {
            return false;
        };
        other.get_team_name().is_some_and(|other| other == team)
    }

    fn tick_in_void(&self, _dyn_self: &dyn EntityBase) {
        self.get_entity()
            .remove_with_cause(EntityRemoveCause::OutOfWorld);
    }

    /// Returns if damage was successful or not
    fn damage(&self, caller: &dyn EntityBase, amount: f32, damage_type: DamageType) -> bool {
        caller.damage_with_context(caller, amount, damage_type, None, None, None)
    }

    fn on_lightning_strike(
        &self,
        caller: &dyn EntityBase,
        lightning: &lightning::LightningBoltEntity,
    ) {
        // Vanilla `Entity.thunderHit` hits entities with 5 damage and sets them on fire for 8 seconds.
        self.set_on_fire_by(Combuster::Entity(lightning.get_entity().entity_id), 8.0);
        let cause = lightning.get_cause();
        self.damage_with_context(
            caller,
            5.0,
            DamageType::LIGHTNING_BOLT,
            None,
            Some(lightning),
            cause.as_deref().map(|p| p as &dyn EntityBase),
        );
    }

    /// Leashed by four points when the holder supports it (horses, sniffers).
    fn support_quad_leash(&self) -> bool {
        false
    }

    /// Holds a leash by four points (ghasts).
    fn support_quad_leash_as_holder(&self) -> bool {
        false
    }

    /// Notifies this leash holder that an entity leashed to it experienced an elastic interaction.
    fn notify_leash_holder(&self, _leashed: &dyn EntityBase) {}

    /// Checks whether this entity can accept the given passenger.
    fn can_add_passenger(&self, passenger: &dyn EntityBase) -> bool {
        let passengers = self
            .get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        passengers.len() < self.max_passengers()
            && !passengers
                .iter()
                .any(|p| p.get_entity().entity_id == passenger.get_entity().entity_id)
    }

    /// Maximum number of passengers this entity can carry.
    fn max_passengers(&self) -> usize {
        1
    }

    /// Whether this entity is a flying vehicle exempt from floating-vehicle kicks.
    fn is_flying_vehicle(&self) -> bool {
        false
    }

    /// Called after a passenger has been added to this entity.
    fn on_passenger_added(&self, _passenger: &dyn EntityBase, _is_first_passenger: bool) {}

    /// Called after a passenger has been removed from this entity.
    fn on_passenger_removed(&self, _passenger: &dyn EntityBase, _is_last_passenger: bool) {}

    fn leash_snap_distance(&self) -> f64 {
        Entity::LEASH_SNAP_DISTANCE
    }

    fn leash_elastic_distance(&self) -> f64 {
        Entity::LEASH_ELASTIC_DISTANCE
    }
    fn is_spectator(&self) -> bool {
        false
    }

    /// Called on the old holder after an entity leashed to it was unleashed.
    fn notify_leashee_removed(&self) {}

    /// Vanilla `Entity.canInteractWithLevel`, using `LivingEntity.isAlive` for living entities.
    fn can_interact_with_level(&self) -> bool {
        self.get_living_entity()
            .map_or_else(|| self.get_entity().is_alive(), LivingEntity::is_alive)
            && !self.is_spectator()
    }

    fn can_be_seen_by_anyone(&self) -> bool {
        self.get_living_entity()
            .is_some_and(|living| !self.is_spectator() && living.is_alive())
    }

    fn is_visible_and_vulnerable(&self) -> bool {
        self.get_living_entity()
            .is_some_and(|living| !living.entity.invulnerable.load(Ordering::Relaxed))
            && self.can_be_seen_by_anyone()
    }

    fn can_be_seen_as_enemy(&self) -> bool {
        self.is_visible_and_vulnerable()
    }

    fn is_stepping_carefully(&self) -> bool {
        self.get_entity().is_sneaking()
    }

    fn dampens_vibrations(&self) -> bool {
        false
    }

    fn is_collidable(&self, _entity: Option<&dyn EntityBase>) -> bool {
        false
    }

    fn can_hit(&self) -> bool {
        false
    }

    /// Called while the entity is at the top of a bubble column. Projectiles get the uncapped push.
    fn on_above_bubble_column(&self, drag_down: bool, pos: &BlockPos) {
        let entity = self.get_entity();
        if self.get_projectile_owner().is_some() {
            bubble_column::push_projectile(entity, drag_down, true);
        } else {
            bubble_column::push_entity(entity, drag_down, true);
        }
        bubble_column::send_bubble_column_particles(&entity.world.load(), pos);
    }

    /// Called while the entity is inside a bubble column, below its top.
    fn on_inside_bubble_column(&self, drag_down: bool) {
        let entity = self.get_entity();
        if self.get_projectile_owner().is_some() {
            bubble_column::push_projectile(entity, drag_down, false);
        } else {
            bubble_column::push_entity(entity, drag_down, false);
        }
    }

    /// Whether a projectile bounces back off the world border instead of hitting it, like arrows and bobbers.
    fn should_bounce_on_world_border(&self) -> bool {
        false
    }

    /// Lets the exploding entity change how much a block resists its explosion.
    fn get_block_explosion_resistance(&self, _block: &Block, resistance: f32) -> f32 {
        resistance
    }

    fn can_be_hit_by_projectile(&self) -> bool {
        self.get_entity().is_alive() && self.can_hit()
    }

    /// What a projectile hitting this entity does instead of hitting it.
    fn deflection(&self, _projectile: &dyn EntityBase) -> ProjectileDeflection {
        projectile_deflection::default_deflection(self.get_entity())
    }

    /// Whether a projectile that hit this entity bounces off or stops, `was_hurt` telling if the
    /// hit did damage. Endermen let missed projectiles fly on.
    fn projectile_receives_side_effects_on_hit(&self, _was_hurt: bool) -> bool {
        true
    }

    /// Whether this projectile accepts a deflection right now.
    fn can_be_deflected(&self) -> bool {
        true
    }

    /// Runs after this projectile was deflected, `by_attack` when a player hit it.
    fn on_deflection(&self, _by_attack: bool) {}

    /// The horizontal direction a living entity hit by this projectile is pushed away from.
    /// `None` for anything that isn't a projectile.
    fn hurt_knockback_direction(&self, _hurt: &Entity) -> Option<(f64, f64)> {
        self.get_projectile_owner().map(|_| {
            let velocity = self.get_entity().velocity.load();
            (velocity.x, velocity.z)
        })
    }

    fn is_immobile(&self) -> bool {
        self.get_living_entity()
            .is_some_and(LivingEntity::is_dead_or_dying)
    }

    fn is_effective_ai(&self) -> bool {
        self.get_mob()
            .is_none_or(|mob| !mob.get_mob_entity().is_no_ai())
    }

    fn get_controlling_passenger(&self) -> Option<Arc<dyn EntityBase>> {
        None
    }

    /// The seat of `passenger` relative to this entity, when the extracted attachment points
    /// don't describe it.
    fn passenger_attachment_point(
        &self,
        _passenger: &dyn EntityBase,
        _index: usize,
    ) -> Option<Vector3<f64>> {
        None
    }

    fn vehicle_attachment_point(&self, _vehicle: &dyn EntityBase) -> Option<Vector3<f64>> {
        None
    }

    fn on_rider_positioned(&self, _passenger: &dyn EntityBase) {}

    fn hurt_gear_slots(&self, _gear: GearDamage) -> &'static [EquipmentSlot] {
        &[]
    }

    fn can_control_vehicle(&self) -> bool {
        !self
            .get_entity()
            .entity_type
            .has_tag(&tag::EntityType::MINECRAFT_NON_CONTROLLING_RIDER)
    }

    fn is_flutterer(&self) -> bool {
        false
    }

    fn set_sprinting(&self, is_sprinting: bool) {
        if let Some(living) = self.get_living_entity() {
            living.set_sprinting(is_sprinting);
        } else {
            self.get_entity().set_sprinting(is_sprinting);
        }
    }

    fn get_block_speed_factor(&self) -> f32 {
        self.get_living_entity().map_or_else(
            || self.get_entity().get_block_speed_factor(),
            LivingEntity::get_block_speed_factor,
        )
    }

    /// Vanilla `getSoundSource`.
    fn sound_source(&self) -> SoundCategory {
        self.get_entity().entity_type.sound_source
    }

    /// Vanilla `Entity.playSound`: at the entity, in its sound source, unless it is silent.
    fn play_entity_sound(&self, sound: Sound, volume: f32, pitch: f32) {
        let entity = self.get_entity();
        if !entity.is_silent() {
            entity.world.load().play_sound_fine(
                sound,
                self.sound_source(),
                &entity.pos.load(),
                volume,
                pitch,
            );
        }
    }

    /// Vanilla `getMovementEmission`.
    fn movement_emission(&self) -> MovementEmission {
        self.get_entity().entity_type.movement_emission
    }

    /// Vanilla `nextStep`: the `move_dist` at which the next step sound and event happen.
    fn next_step(&self) -> f32 {
        self.get_entity().default_next_step()
    }

    /// Vanilla `playStepSound`.
    fn play_step_sound(&self, _pos: &BlockPos, state: &BlockState) {
        self.play_block_step_sound(state);
    }

    /// The base `Entity.playStepSound`: the step sound of the block walked on.
    fn play_block_step_sound(&self, state: &BlockState) {
        let sound_type = state.get_sound_type();
        self.play_entity_sound(
            sound_type.step_sound,
            sound_type.volume * 0.15,
            sound_type.pitch,
        );
    }

    /// Vanilla `getSwimSound`.
    fn get_swim_sound(&self) -> Option<Sound> {
        self.get_entity().entity_type.swim_sound
    }

    /// Vanilla `playSwimSound`.
    fn play_swim_sound(&self, volume: f32) {
        self.play_default_swim_sound(volume);
    }

    /// The base `Entity.playSwimSound`.
    fn play_default_swim_sound(&self, volume: f32) {
        if let Some(sound) = self.get_swim_sound() {
            let pitch = (rand::random::<f32>() - rand::random::<f32>()).mul_add(0.4, 1.0);
            self.play_entity_sound(sound, volume, pitch);
        }
    }

    /// Vanilla `getSwimSplashSound`.
    fn get_swim_splash_sound(&self) -> Option<Sound> {
        self.get_entity().entity_type.swim_splash_sound
    }

    /// Vanilla `getSwimHighSpeedSplashSound`.
    fn get_swim_high_speed_splash_sound(&self) -> Option<Sound> {
        self.get_entity().entity_type.swim_high_speed_splash_sound
    }

    /// Vanilla `doWaterSplashEffect`, run when the entity enters water.
    fn do_water_splash_effect(&self, caller: &dyn EntityBase) {
        self.get_entity().water_splash_effect(caller);
    }

    /// Vanilla `LivingEntity.getFallSounds`: the small and big fall damage sounds.
    fn get_fall_sounds(&self) -> (Sound, Sound) {
        let entity_type = self.get_entity().entity_type;
        (
            entity_type
                .small_fall_sound
                .unwrap_or(Sound::EntityGenericSmallFall),
            entity_type
                .big_fall_sound
                .unwrap_or(Sound::EntityGenericBigFall),
        )
    }

    /// Vanilla `isFlapping`: whether moving through the air plays `on_flap` and emits `FLAP`.
    fn is_flapping(&self) -> bool {
        false
    }

    /// Vanilla `onFlap`.
    fn on_flap(&self) {}

    /// Vanilla `isOnRails`: rail-riding entities step even when not on the ground.
    fn is_on_rails(&self) -> bool {
        false
    }

    /// Custom Y-axis velocity drag multiplier applied during `travel_in_air`.
    /// Bats return `Some(0.6)` to match vanilla's `travel()` override.
    fn get_y_velocity_drag(&self) -> Option<f64> {
        None
    }

    fn java_spawn_metadata(&self, version: JavaMinecraftVersion) -> Option<Box<[u8]>> {
        if version < JavaMinecraftVersion::V_1_9 {
            let entity = self.get_entity();
            let shared_flags = entity.flags.load(Ordering::Relaxed);
            return (shared_flags != 0).then(|| {
                // (0 << 5) | 0 = 0 (type: byte, index: 0 flags), value, 127 (terminator)
                Box::<[u8]>::from([0x00u8, shared_flags as u8, 127u8])
            });
        }
        self.get_mob().map_or_else(
            || {
                let entity = self.get_entity();
                let shared_flags = entity.flags.load(Ordering::Relaxed);
                (shared_flags != 0).then(|| {
                    let mut buf = Vec::new();
                    let _ = Metadata::new(
                        pumpkin_data::tracked_data::entity::DATA_SHARED_FLAGS_ID,
                        shared_flags,
                    )
                    .write(&mut buf, &version);
                    buf.put_u8(255);
                    buf.into_boxed_slice()
                })
            },
            |mob| mob.mob_java_spawn_metadata(version),
        )
    }

    fn send_bedrock_spawn_packet(&self, client: &BedrockClient) {
        let entity = self.get_entity();
        let runtime_id = entity.entity_id as u64;
        let identifier = self
            .get_mob()
            .and_then(mob::Mob::mob_bedrock_identifier)
            .unwrap_or_else(|| entity_type_to_bedrock_identifier(entity.entity_type));
        let mut metadata = entity.bedrock_metadata();
        if let Some(extra_meta) = self.entity_bedrock_spawn_metadata() {
            metadata.merge(extra_meta);
        }
        if let Some(mob) = self.get_mob()
            && let Some(mob_metadata) = mob.mob_bedrock_spawn_metadata()
        {
            metadata.merge(mob_metadata);
        }
        let packet = CAddActor {
            target_actor_id: VarLong(runtime_id as i64),
            target_runtime_id: VarULong(runtime_id),
            actor_type: identifier.to_string(),
            position: self.bedrock_pos().to_f32_lossy(),
            velocity: entity.velocity.load().to_f32_lossy(),
            rotation: Vector2::new(entity.pitch.load(), entity.yaw.load()),
            y_head_rotation: entity.head_yaw.load(),
            y_body_rotation: entity.body_yaw.load(),
            attributes_list: Vec::new(),
            actor_data: metadata,
            // TODO: Bedrock `climate_variant` property for pig/cow/chicken (`TemperatureVariantAnimal`)
            // empty -> client picks its own variant.
            synced_properties: PropertySyncData {
                int_entries_list: std::collections::HashMap::new(),
                float_entries_list: std::collections::HashMap::new(),
            },
            actor_links: entity.bedrock_actor_links(),
            passenger_of_block: None,
        };
        if let Ok(data) = client.serialize_packet(&packet) {
            client.try_enqueue_packet(data);
        }
    }

    fn send_java_spawn_packet(&self, client: &JavaClient) {
        let entity = self.get_entity();
        let metadata = self.java_spawn_metadata(CURRENT_MC_VERSION);
        let spawn_packet = entity.create_spawn_packet();
        if let Ok(data) = client.serialize_packet(&spawn_packet) {
            client.try_enqueue_packet(data);
        }
        if let Some(meta) = metadata {
            let meta_packet = CSetEntityMetadata::new(entity.entity_id.into(), meta);
            if let Ok(meta_data) = client.serialize_packet(&meta_packet) {
                client.try_enqueue_packet(meta_data);
            }
        }
        let holder = entity
            .get_leash_holder()
            .map(|holder| holder.get_entity().entity_id);
        if let Some(holder_id) = holder {
            let link_packet = pumpkin_protocol::java::client::play::CSetEntityLink::new(
                entity.entity_id,
                holder_id,
                true,
            );
            if let Ok(link_data) = client.serialize_packet(&link_packet) {
                client.try_enqueue_packet(link_data);
            }
        }
    }

    fn damage_with_context(
        &self,
        caller: &dyn EntityBase,
        amount: f32,
        damage_type: DamageType,
        position: Option<Vector3<f64>>,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> bool {
        if let Some(living) = caller.get_living_entity() {
            return living.damage_with_context(
                caller,
                amount,
                damage_type,
                position,
                source,
                cause,
            );
        }
        false
    }

    /// Called when a player right-clicks this entity with an item.
    /// Called when a player right-clicks this entity with an item.
    /// Returns true if the interaction was handled.
    fn interact(&self, _player: &Arc<Player>, _item_stack: &mut ItemStack) -> bool {
        false
    }

    fn interact_with_hand(
        &self,
        player: &Arc<Player>,
        item_stack: &mut ItemStack,
        hand: pumpkin_util::Hand,
    ) -> Option<bool> {
        interact_with_shears(self, player, item_stack, hand)
    }

    /// Vanilla `Entity.interact`, `location` is relative to this entity.
    fn interact_at(
        &self,
        player: &Arc<Player>,
        item_stack: &mut ItemStack,
        hand: pumpkin_util::Hand,
        _location: Vector3<f64>,
    ) -> Option<bool> {
        self.interact_with_hand(player, item_stack, hand)
    }

    fn set_on_fire_for(&self, seconds: f32) {
        self.set_on_fire_by(Combuster::Nothing, seconds);
    }

    /// Returns `false` if a plugin does not let `combuster` set this entity on fire.
    fn set_on_fire_by(&self, combuster: Combuster, seconds: f32) -> bool {
        let entity = self.get_entity();
        // Exclude fire-immune entities (ex. certain items) from burn damage
        if entity.is_fire_immune() {
            return true;
        }
        let Some(seconds) = combuster.ask(entity, seconds) else {
            return false;
        };
        self.set_on_fire_for_ticks((seconds * 20.0).floor() as u32);
        true
    }

    /// Vanilla `Entity.lavaIgnite`.
    fn lava_ignite(&self, pos: BlockPos) {
        const LAVA_SECONDS: f32 = 15.0;
        let entity = self.get_entity();
        if self.get_living_entity().is_some() && entity.fire_ticks.load(Ordering::Relaxed) <= 0 {
            self.set_on_fire_by(Combuster::Block(pos), LAVA_SECONDS);
        } else if !entity.is_fire_immune() {
            self.set_on_fire_for_ticks((LAVA_SECONDS * 20.0) as u32);
        }
    }

    fn set_on_fire_for_ticks(&self, ticks: u32) {
        let entity = self.get_entity();
        let ticks = self
            .get_living_entity()
            .map_or(ticks, |living| living.burning_ticks(ticks));
        if entity.fire_ticks.load(Ordering::Relaxed) < ticks as i32 {
            entity.fire_ticks.store(ticks as i32, Ordering::Relaxed);
        }
        // TODO: defrost
    }

    /// Called when a player collides with an entity
    fn on_player_collision(&self, _player: &Arc<Player>) {}

    /// When false, world tick skips the player-touch scan for this entity.
    fn receives_player_touch(&self) -> bool {
        false
    }

    fn is_passenger(&self) -> bool {
        self.get_entity().has_vehicle()
    }

    fn is_vehicle(&self) -> bool {
        self.get_entity().has_passengers()
    }

    fn has_passenger(&self, other: &dyn EntityBase) -> bool {
        self.get_entity()
            .has_passenger(other.get_entity().entity_id)
    }

    /// Vanilla `Entity.getRootVehicle`: walk up the ride chain.
    fn root_vehicle_id(&self) -> i32 {
        let mut current_id = self.get_entity().entity_id;
        let mut vehicle = self.get_entity().get_vehicle();
        while let Some(ridden) = vehicle {
            current_id = ridden.get_entity().entity_id;
            vehicle = ridden.get_entity().get_vehicle();
        }
        current_id
    }

    /// Vanilla `Entity.isPassengerOfSameVehicle`.
    fn is_passenger_of_same_vehicle(&self, other: &dyn EntityBase) -> bool {
        self.root_vehicle_id() == other.root_vehicle_id()
    }

    /// Vanilla `getDismountLocationForPassenger`.
    fn dismount_location_for_passenger(&self, _passenger: &dyn EntityBase) -> Vector3<f64> {
        dismount_helper::vehicle_top(self.get_entity())
    }

    /// Vanilla `MinecartCollisionContext`: blocks whose collision this entity ignores.
    fn ignored_block_collisions(&self) -> Option<(BlockPos, Option<BlockPos>)> {
        None
    }

    /// Vanilla `NewMinecartBehavior.lerpSteps`: the track steps the tracker sends instead of
    /// move packets.
    fn minecart_lerp_steps(
        &self,
    ) -> Option<&std::sync::Mutex<Vec<pumpkin_protocol::java::client::play::MinecartStep>>> {
        None
    }

    /// Vanilla `getKnownMovement`: a player's last client move, or its vehicle's when it
    /// doesn't steer; a vehicle steered by a player moves as that player.
    fn known_movement(&self) -> Vector3<f64> {
        let base = self.get_entity();
        if self.get_player().is_some() {
            if let Some(vehicle) = base.get_vehicle()
                && vehicle
                    .get_controlling_passenger()
                    .is_none_or(|controller| controller.get_entity().entity_id != base.entity_id)
            {
                return vehicle.known_movement();
            }
            return base.movement.load();
        }
        if base.is_alive()
            && let Some(controller) = self.get_controlling_passenger()
            && controller.get_player().is_some()
        {
            return controller.known_movement();
        }
        base.velocity.load()
    }

    /// Vanilla `checkFallDamage` after a move.
    fn check_fall_damage(&self, caller: &dyn EntityBase, y_motion: f64, on_ground: bool) {
        if let Some(living) = self.get_living_entity() {
            living.fall(caller, y_motion, on_ground);
        } else {
            self.get_entity()
                .check_fall_damage(caller, y_motion, on_ground);
        }
    }

    /// Vanilla `causeFallDamage`.
    fn cause_fall_damage(
        &self,
        caller: &dyn EntityBase,
        fall_distance: f64,
        damage_modifier: f32,
    ) -> bool {
        self.get_living_entity().map_or_else(
            || {
                self.get_entity()
                    .cause_fall_damage(fall_distance, damage_modifier)
            },
            |living| living.handle_fall_damage(caller, fall_distance, damage_modifier),
        )
    }

    /// Vanilla `getPistonPushReaction() == PushReaction.IGNORE_ENTITY`.
    fn ignores_pistons(&self) -> bool {
        matches!(
            self.get_entity().entity_type.id,
            id if id == EntityType::AREA_EFFECT_CLOUD.id
                || id == EntityType::BLOCK_DISPLAY.id
                || id == EntityType::ITEM_DISPLAY.id
                || id == EntityType::TEXT_DISPLAY.id
                || id == EntityType::INTERACTION.id
                || id == EntityType::MARKER.id
                || id == EntityType::OMINOUS_ITEM_SPAWNER.id
        )
    }

    fn move_entity(&self, caller: &dyn EntityBase, motion: Vector3<f64>) {
        self.get_entity().move_entity(caller, motion);
    }

    fn is_pushable(&self) -> bool {
        false
    }

    /// Vanilla `LivingEntity.onClimbable`.
    fn on_climbable(&self) -> bool {
        self.get_living_entity()
            .is_some_and(living::LivingEntity::on_climbable)
    }

    fn is_ignoring_block_triggers(&self) -> bool {
        self.get_mob().is_some_and(mob::Mob::ignores_block_triggers)
    }

    fn push(&self, entity: &dyn EntityBase) {
        push_apart(self, entity);
    }

    fn on_hit(&self, _hit: crate::entity::projectile::ProjectileHit) {}

    fn set_paddle_state(&self, _left: bool, _right: bool) {}

    fn is_in_love(&self) -> bool {
        false
    }

    fn is_breeding_ready(&self) -> bool {
        false
    }

    fn reset_love(&self) {}

    fn set_breeding_cooldown(&self, _ticks: i32) {}

    fn is_panicking(&self) -> bool {
        false
    }

    fn get_entity(&self) -> &Entity;

    fn get_living_entity(&self) -> Option<&LivingEntity>;

    /// Moves the game-time stamps this entity type keeps itself (beyond `Entity`,
    /// `LivingEntity`, `MobEntity` and `NeutralMob`, which [`stamps::rebase_entity`] moves) by
    /// `delta` ticks: its clock changed (FINAL §3.8 lazy rebase, S10). Mobs implement
    /// `Mob::mob_rebase_stamps` instead. `delta == 0` must change nothing.
    fn rebase_own_stamps(&self, _delta: i64) {}

    /// Whether this entity takes damage from water.
    fn is_sensitive_to_water(&self) -> bool {
        self.get_mob().is_some_and(mob::Mob::is_sensitive_to_water)
    }

    /// Whether gameplay treats this entity as burning. Mobs like the blaze override it.
    fn is_on_fire(&self) -> bool {
        self.get_mob()
            .map_or_else(|| self.get_entity().is_on_fire(), mob::Mob::is_on_fire)
    }

    /// Puts out the fire, with the hiss if it was burning.
    fn extinguish_fire(&self) {
        let entity = self.get_entity();
        if self.is_on_fire() {
            // Played through the world, so silent entities still hiss.
            let pitch = (rand::random::<f32>() - rand::random::<f32>()).mul_add(0.4, 1.6);
            entity.world.load().play_sound_fine(
                Sound::EntityGenericExtinguishFire,
                self.sound_source(),
                &entity.pos.load(),
                0.7,
                pitch,
            );
        }
        entity.extinguish();
    }

    fn cast_any(&self) -> &dyn std::any::Any;

    fn get_item_entity(&self) -> Option<&ItemEntity> {
        None
    }

    fn get_player(&self) -> Option<&Player> {
        None
    }

    /// The name of an entity without a custom one.
    fn get_type_name(&self) -> TextComponent {
        let key = format!(
            "entity.minecraft.{}",
            self.get_entity().entity_type.resource_name
        );
        TextComponent::translate_cross(key.clone(), key, [])
    }

    /// Should return the name of the entity without click or hover events.
    fn get_name(&self) -> TextComponent {
        self.get_entity()
            .custom_name
            .load()
            .as_ref()
            .clone()
            .unwrap_or_else(|| self.get_type_name())
    }

    /// The name with the colors and affixes of the team. Locks the scoreboard.
    fn get_display_name(&self) -> TextComponent {
        let entity = self.get_entity();
        let name = self.get_name();
        let uuid = entity.entity_uuid.to_string();
        Team::format_name(self.get_team().as_ref(), name.clone())
            .hover_event(HoverEvent::show_entity(
                uuid.clone(),
                entity.entity_type.resource_name.into(),
                Some(name),
            ))
            .insertion(uuid)
    }

    /// Kills the Entity.
    fn kill(&self, caller: &dyn EntityBase) {
        if self.get_living_entity().is_some() {
            caller.damage(caller, f32::MAX, DamageType::GENERIC_KILL);
        } else {
            // TODO this should be removed once all entities are implemented
            self.get_entity()
                .remove_with_cause(EntityRemoveCause::Death);
        }
    }

    fn get_experience_reward(&self, _killer: Option<&dyn EntityBase>) -> u32 {
        0
    }

    fn should_drop_loot(&self) -> bool {
        self.get_living_entity()
            .is_none_or(LivingEntity::should_drop_loot)
    }

    fn should_drop_experience(&self) -> bool {
        self.get_living_entity()
            .is_none_or(LivingEntity::should_drop_experience)
    }

    fn get_base_experience_reward(&self) -> u32 {
        0
    }
}

/// Fires `EntityRemoveEvent(UNLOAD)` for the entities of unloaded chunks.
///
/// Paper (moonrise `ChunkEntitySlices.unload`): after saving them, the entities of an unloaded
/// chunk are removed with `setRemoved(UNLOADED_TO_CHUNK, Cause.UNLOAD)`. Pumpkin has already
/// taken them out of the world, so plugins find them as unplaced entities while it runs.
pub fn fire_unload_remove_events(world: &World, entities: &[Arc<dyn EntityBase>]) {
    if entities.is_empty()
        || !world.has_plugin_handlers::<
            crate::plugin::api::events::entity::entity_remove::EntityRemoveEvent,
        >()
    {
        return;
    }
    world.with_unplaced_entities(entities, || {
        for entity in entities {
            entity
                .get_entity()
                .fire_remove_event(EntityRemoveCause::Unload);
        }
    });
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum RemovalReason {
    Killed,
    Discarded,
    UnloadedToChunk,
    UnloadedWithPlayer,
    ChangedDimension,
}

impl RemovalReason {
    #[must_use]
    pub const fn should_destroy(&self) -> bool {
        match self {
            Self::Killed | Self::Discarded => true,
            Self::UnloadedToChunk | Self::UnloadedWithPlayer | Self::ChangedDimension => false,
        }
    }

    #[must_use]
    pub const fn should_save(&self) -> bool {
        match self {
            Self::Killed | Self::Discarded | Self::UnloadedWithPlayer | Self::ChangedDimension => {
                false
            }
            Self::UnloadedToChunk => true,
        }
    }
}

// IMPORTANT: have that 1 and not 0 because fetch_add returns previous value and 0 would be invalid
static CURRENT_ID: AtomicI32 = AtomicI32::new(1);

/// Position, motion and packed rotation for spawn packets.
struct SpawnState {
    pos: Vector3<f64>,
    velocity: Vector3<f64>,
    pitch: u8,
    yaw: u8,
    head_yaw: u8,
}

const LEASH_AXIS_ELASTICITY: Vector3<f64> = Vector3::new(0.8, 0.2, 0.8);
const LEASH_TORSIONAL_ELASTICITY: f64 = 10.0;
const LEASH_STIFFNESS: f64 = 0.11;
const ENTITY_ATTACHMENT_POINT: Vector3<f64> = Vector3::new(0.0, 0.5, 0.5);
const LEASHER_ATTACHMENT_POINT: Vector3<f64> = Vector3::new(0.0, 0.5, 0.0);
const SHARED_QUAD_ATTACHMENT_POINTS: [Vector3<f64>; 4] = [
    Vector3::new(-0.5, 0.5, 0.5),
    Vector3::new(-0.5, 0.5, -0.5),
    Vector3::new(0.5, 0.5, -0.5),
    Vector3::new(0.5, 0.5, 0.5),
];

const LEASHABLE_SCAN_SIZE: f64 = 32.0;

pub fn can_have_a_leash_attached_to(leashee: &dyn EntityBase, holder: &dyn EntityBase) -> bool {
    let entity = leashee.get_entity();
    let holder = holder.get_entity();
    entity.entity_id != holder.entity_id
        && entity.leash_distance_to(holder) <= leashee.leash_snap_distance()
        && leashee.get_mob().is_none_or(mob::Mob::can_be_leashed)
}

pub fn leashable_in_area(
    world: &World,
    center: Vector3<f64>,
    holder_id: i32,
) -> Vec<Arc<dyn EntityBase>> {
    let half = Vector3::new(
        LEASHABLE_SCAN_SIZE / 2.0,
        LEASHABLE_SCAN_SIZE / 2.0,
        LEASHABLE_SCAN_SIZE / 2.0,
    );
    world
        .get_entities_at_box(&BoundingBox::new(center - half, center + half))
        .into_iter()
        .filter(|other| {
            other
                .get_entity()
                .get_leash_holder()
                .is_some_and(|holder| holder.get_entity().entity_id == holder_id)
        })
        .collect()
}

/// Rotates `vector` around the Y axis.
fn y_rot(vector: Vector3<f64>, angle: f32) -> Vector3<f64> {
    let cos = f64::from(angle.cos());
    let sin = f64::from(angle.sin());
    Vector3::new(
        vector.x * cos + vector.z * sin,
        vector.y,
        vector.z * cos - vector.x * sin,
    )
}

/// Attachment points for the entity's current pose and age, and the scale they grow with.
fn attachments_of(entity: &(impl EntityBase + ?Sized)) -> (&'static EntityAttachments, f64) {
    let base = entity.get_entity();
    let entity_type = base.entity_type;
    let living = entity.get_living_entity();
    let baby = living.is_some_and(LivingEntity::is_baby);
    let attachments = entity_type
        .pose_dimensions(base.pose.load(), baby)
        .map(|pose| &pose.attachments)
        .or_else(|| entity_type.baby_attachments.as_ref().filter(|_| baby))
        .unwrap_or(&entity_type.attachments);
    // The scale the current dimensions were built with, like vanilla's scaled attachments
    (attachments, f64::from(base.scale.load()))
}

pub(crate) fn attachment_point(point: [f64; 3], scale: f64, yaw: f32) -> Vector3<f64> {
    let [x, y, z] = point;
    y_rot(Vector3::new(x, y, z) * scale, -yaw.to_radians())
}

pub(crate) fn average_passenger_attachment(entity: &(impl EntityBase + ?Sized)) -> Vector3<f64> {
    let (attachments, scale) = attachments_of(entity);
    let points = attachments.passenger;
    if points.is_empty() {
        return Vector3::default();
    }
    points.iter().fold(Vector3::default(), |sum, point| {
        sum + Vector3::new(point[0], point[1], point[2])
    }) * (scale / points.len() as f64)
}

pub fn default_passenger_attachment_point(
    vehicle: &dyn EntityBase,
    index: usize,
) -> Option<Vector3<f64>> {
    let (seats, scale) = attachments_of(vehicle);
    let seat = *seats.passenger.get(index).or(seats.passenger.last())?;
    Some(attachment_point(
        seat,
        scale,
        vehicle.get_entity().yaw.load(),
    ))
}

/// Moves `passenger` onto its seat on `vehicle`.
pub fn position_rider(vehicle: &dyn EntityBase, passenger: &dyn EntityBase) {
    let vehicle_entity = vehicle.get_entity();
    let passenger_entity = passenger.get_entity();
    let Some(index) = vehicle_entity
        .passengers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .position(|other| other.get_entity().entity_id == passenger_entity.entity_id)
    else {
        return;
    };
    let Some(seat) = vehicle
        .passenger_attachment_point(passenger, index)
        .or_else(|| default_passenger_attachment_point(vehicle, index))
    else {
        return;
    };
    let offset = passenger
        .vehicle_attachment_point(vehicle)
        .unwrap_or_else(|| {
            let (own, own_scale) = attachments_of(passenger);
            attachment_point(own.vehicle, own_scale, passenger_entity.yaw.load())
        });
    passenger_entity.set_pos(vehicle_entity.pos.load() + seat - offset);
    vehicle.on_rider_positioned(passenger);
}

/// Places every rider of `vehicle`, and their riders, after the vehicle has moved.
pub fn position_riders(vehicle: &dyn EntityBase) {
    let passengers = vehicle
        .get_entity()
        .passengers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    for passenger in passengers {
        position_rider(vehicle, passenger.as_ref());
        position_riders(passenger.as_ref());
    }
}

/// A portal trip that [`Entity::tick_portal`] started.
pub struct PortalTrip {
    pub portal_type: PortalType,
    /// Vanilla `FallingBlockEntity.teleport`: `fromOrToEnd`, the old or the new level is the End
    /// and they differ.
    pub from_or_to_end: bool,
    /// A copy whose trip finishes later (free region loops, Nether trips): see [`Self::finish`].
    copy: Option<PendingCopy>,
}

impl PortalTrip {
    /// The original's tick is over: `left_result` says whether it ended (landed as a block,
    /// broke, dropped or timed out) and `velocity` is its velocity at the end of the tick. A
    /// copy still on its way uses them if its trip is refused: then vanilla's `teleport` never
    /// happened, so exactly one sand may stay: the original's result, or (when there is none)
    /// the copy back in the original's place. Dropping the trip without this counts as "no
    /// result".
    pub fn finish(mut self, left_result: bool, velocity: Vector3<f64>) {
        if let Some(copy) = &mut self.copy {
            copy.original_left_result = left_result;
            copy.original_velocity = Some(velocity);
        }
    }
}

type PortalSearch =
    std::pin::Pin<Box<dyn std::future::Future<Output = Option<TeleportTransition>> + Send>>;

/// A portal copy whose destination is still being searched; it travels on a task once the trip
/// is dropped ([`PortalTrip::finish`]), so the task knows the original's fate.
struct PendingCopy {
    server: Arc<Server>,
    copy: Option<Arc<dyn EntityBase>>,
    search: Option<PortalSearch>,
    original_left_result: bool,
    original_velocity: Option<Vector3<f64>>,
}

impl Drop for PendingCopy {
    fn drop(&mut self) {
        let (Some(copy), Some(search)) = (self.copy.take(), self.search.take()) else {
            return;
        };
        let left_result = self.original_left_result;
        let velocity = self.original_velocity;
        let server = self.server.clone();
        self.server.spawn_task(async move {
            let transition = search.await;
            if transition.is_none() {
                if left_result {
                    // Refused after the original landed: vanilla has only that result.
                    return;
                }
                if let Some(velocity) = velocity {
                    copy.get_entity().velocity.store(velocity);
                }
            }
            arrive_through_portal_async(&server, copy, transition).await;
        });
    }
}

/// The longest a server tick waits for a portal destination (chunk loads, plugins) before the
/// trip goes on a task; vanilla waits without a limit.
const PORTAL_SEARCH_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// sandfix: the longest a free region tick waits for a portal destination (about one tick; a
/// warm End answers at the first poll). Longer, the trip goes on a task (Folia's
/// `portalAsync`), so a cold End or a slow plugin never stalls the region.
const FREE_PORTAL_SEARCH_WAIT: std::time::Duration = std::time::Duration::from_millis(50);

fn crosses_the_end(from: &World, to: &World) -> bool {
    (from.dimension == Dimension::THE_END) != (to.dimension == Dimension::THE_END)
}

/// The destination search of a trip, done in the entity's own turn as vanilla does
/// (`getPortalDestination` loads the chunks and runs the events synchronously). The thread
/// leaves its region elements for the whole search, the first poll included (it may run a
/// plugin's portal event, which takes a plugin root), as for a blocking plugin event. `Err`
/// gives the search back if it did not end within `wait`.
fn search_in_tick(
    server: &Arc<Server>,
    search: PortalSearch,
    wait: std::time::Duration,
) -> Result<Option<TeleportTransition>, PortalSearch> {
    crate::server::regions::gate::suspended(|| {
        // A plugin's portal event may admit a main-token chain while polled here; a search
        // over the wait goes on elsewhere, so this region thread does not stay its code.
        crate::server::regions::borrow::admissions_stay_inside(|| {
            let mut search = match poll_search(server, search) {
                Ok(transition) => return Ok(transition),
                Err(search) => search,
            };
            let waited = crate::plugin::PluginManager::block_on(server, async {
                tokio::time::timeout(wait, search.as_mut()).await.ok()
            });
            waited.ok_or(search)
        })
    })
}

/// vpsand: a portal trip that leaves a copy behind the portal (vanilla `teleportCrossDimension`
/// makes the new entity and removes the old one; only falling blocks do it here). Returns `None`
/// where vanilla's `teleport` does not happen and the original stays.
///
/// An end portal trip inside the server tick (`global`, lockstep regions; decided by the
/// thread, so a free region tick that is still running while the loops switch to lockstep stays
/// free) is decided in the entity's turn: the original only goes if the copy really travels,
/// and the copy enters its level, with its end platform, right after the source level ticked
/// ([`Server::queue_portal_arrival`]).
///
/// sandfix: on free region loops an end portal trip is decided in the entity's turn too (the
/// search only reads: the platform is deferred), waiting at most
/// [`FREE_PORTAL_SEARCH_WAIT`], the region thread leaving its elements; the copy is handed to
/// the region that owns its arrival chunk ([`region_portal`]): the copies of one source tick
/// enter together at the start of the destination's first tick one tick after the source's,
/// so a duper's copies keep their spacing, as vanilla's do.
///
/// Otherwise (Nether trips, whose search writes portals into the other world; a search over
/// the wait: a cold End, a slow plugin) the trip finishes on a task after the original's tick
/// ([`PortalTrip::finish`]), as Folia's `portalAsync`.
fn send_portal_copy(
    server: &Arc<Server>,
    source: &Arc<World>,
    copy: Arc<dyn EntityBase>,
    portal_type: PortalType,
    destination: Arc<World>,
    source_portal: Option<SourcePortalInfo>,
) -> Option<PortalTrip> {
    let in_server_tick = portal_type == PortalType::End
        && !crate::server::regions::scheduler::on_driver_thread()
        && !server.regions_free();
    let from_or_to_end = crosses_the_end(source, &destination);
    let search: PortalSearch = {
        let source = source.clone();
        let copy = copy.clone();
        Box::pin(async move {
            portal_type
                .get_portal_destination(
                    &source,
                    destination,
                    copy.as_ref(),
                    source_portal.as_ref(),
                    true,
                )
                .await
                .filter(|transition| source.allows_portal_to(&transition.new_world))
        })
    };
    // End trips are decided in the entity's turn in every mode (sandfix: free loops too).
    let search = if portal_type == PortalType::End {
        let wait = if in_server_tick {
            PORTAL_SEARCH_WAIT
        } else {
            FREE_PORTAL_SEARCH_WAIT
        };
        match search_in_tick(server, search, wait) {
            Ok(transition) => {
                let transition = transition?;
                let trip = PortalTrip {
                    portal_type,
                    from_or_to_end: crosses_the_end(source, &transition.new_world),
                    copy: None,
                };
                if in_server_tick {
                    server.queue_portal_arrival(source, copy, transition);
                } else {
                    queue_region_arrival(server, source, copy, transition);
                }
                return Some(trip);
            }
            Err(search) => {
                if in_server_tick {
                    tracing::warn!(
                        "A portal destination took longer than {PORTAL_SEARCH_WAIT:?}; the copy travels on a task"
                    );
                }
                search
            }
        }
    } else {
        search
    };
    Some(PortalTrip {
        portal_type,
        from_or_to_end,
        copy: Some(PendingCopy {
            server: server.clone(),
            copy: Some(copy),
            search: Some(search),
            original_left_result: false,
            original_velocity: None,
        }),
    })
}

/// Polls a destination search once, with the runtime entered; `Err` gives it back if it waits
/// (chunk loads, plugin handlers).
fn poll_search(
    server: &Arc<Server>,
    mut search: PortalSearch,
) -> Result<Option<TeleportTransition>, PortalSearch> {
    let polled = {
        let _runtime = server.runtime.enter();
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        search.as_mut().poll(&mut context)
    };
    match polled {
        std::task::Poll::Ready(transition) => Ok(transition),
        std::task::Poll::Pending => Err(search),
    }
}

/// sandfix: a free-loop portal copy whose destination is known is handed to the region that
/// owns the arrival chunk ([`region_portal`]); it enters there as one core root with the
/// platform and arrival chunks borrowed ([`arrive_through_portal`]). A level without regions:
/// on a task, as before.
fn queue_region_arrival(
    server: &Arc<Server>,
    source: &World,
    copy: Arc<dyn EntityBase>,
    transition: TeleportTransition,
) {
    if transition.new_world.regions().is_none() {
        let server_for_task = server.clone();
        server.spawn_task(async move {
            arrive_through_portal_async(&server_for_task, copy, Some(transition)).await;
        });
        return;
    }
    region_portal::queue(server, source, copy, transition);
}

/// Moves a portal copy (not in any world yet) to its destination, before the core root of
/// its arrival, as before vpsand: the root then borrows where the copy already is.
///
/// Vanilla `teleportSetPosition` with the transition's relatives (`Relative.DELTA`): the velocity
/// is turned by the rotation of the trip ([`crate::world::portal::rotate_portal_velocity`]).
fn move_portal_copy(entity: &Arc<dyn EntityBase>, transition: &TeleportTransition) {
    let base = entity.get_entity();
    base.set_world(transition.new_world.clone());
    base.set_pos(transition.position);
    let (from_yaw, from_pitch) = (base.yaw.load(), base.pitch.load());
    let to_yaw = transition.yaw.unwrap_or(from_yaw);
    let to_pitch = transition.pitch.unwrap_or(from_pitch);
    base.velocity
        .store(crate::world::portal::rotate_portal_velocity(
            base.velocity.load(),
            from_yaw,
            from_pitch,
            to_yaw,
            to_pitch,
        ));
    base.yaw.store(to_yaw);
    base.pitch.store(to_pitch);
}

/// Places a moved portal copy ([`move_portal_copy`]) in its destination: the end platform
/// first, then the copy, then the portal ticket (vanilla `getPortalDestination` +
/// `addDuringTeleport`). The caller is a core root (or `global`); the platform's and the
/// arrival's chunks are borrowed up front.
fn place_portal_copy(entity: &Arc<dyn EntityBase>, transition: &mut TeleportTransition) {
    let world = transition.new_world.clone();
    World::borrow_for_teleport(entity, &world, transition.position);
    if let Some(platform) = &transition.end_platform {
        for (x, z) in platform.corners() {
            World::borrow_position_for_chain(&world, x, z);
        }
    }
    transition.create_end_platform();
    let base = entity.get_entity();
    if world.add_entity_silent(entity.clone()) {
        transition.place_portal_ticket();
    } else {
        tracing::warn!(
            "A portal copy ({}) could not enter {}: its uuid is taken there",
            base.entity_uuid,
            world.dimension.minecraft_name
        );
    }
}

/// A queued portal copy enters its world ([`Server::land_portal_arrivals`]), as one core root.
pub(crate) fn arrive_through_portal(
    server: &Arc<Server>,
    entity: Arc<dyn EntityBase>,
    mut transition: TeleportTransition,
) {
    let chunk = BlockPos::floored_v(transition.position).chunk_position();
    if !transition.new_world.level.is_chunk_loaded(&chunk) {
        // Unloaded since the destination was found: load it on a task.
        let server_for_task = server.clone();
        server.spawn_task(async move {
            arrive_through_portal_async(&server_for_task, entity, Some(transition)).await;
        });
        return;
    }
    move_portal_copy(&entity, &transition);
    server
        .plugin_manager
        .run_as_core_root(server, || place_portal_copy(&entity, &mut transition));
}

/// A queued portal copy at shutdown, when no tick runs any more.
pub(crate) fn arrive_through_portal_now(
    entity: &Arc<dyn EntityBase>,
    mut transition: TeleportTransition,
) {
    move_portal_copy(entity, &transition);
    place_portal_copy(entity, &mut transition);
}

/// [`arrive_through_portal_async`] of a queued copy whose destination is known.
pub(crate) async fn arrive_through_portal_async_pub(
    server: &Arc<Server>,
    entity: Arc<dyn EntityBase>,
    transition: TeleportTransition,
) {
    arrive_through_portal_async(server, entity, Some(transition)).await;
}

/// The arrival of a portal copy on a task. Without a destination (refused, cancelled) the copy
/// goes back where the original was (the caller drops it instead when the original left a
/// result, [`PortalTrip::finish`]).
async fn arrive_through_portal_async(
    server: &Arc<Server>,
    entity_arc: Arc<dyn EntityBase>,
    mut transition: Option<TeleportTransition>,
) {
    if let Some(transition) = &transition {
        move_portal_copy(&entity_arc, transition);
    }
    let (world, position) = {
        let base = entity_arc.get_entity();
        (base.world.load_full(), base.pos.load())
    };
    world
        .level
        .get_or_fetch_chunk(BlockPos::floored_v(position).chunk_position(), |_| ())
        .await;
    // S8: the arrival is a core root (the destination's owner may be ticking); the platform's
    // and the copy's chunks are borrowed. `global`: as before.
    server
        .plugin_manager
        .run_as_core_root_async(async {
            if let Some(transition) = &mut transition {
                place_portal_copy(&entity_arc, transition);
            } else {
                crate::world::World::borrow_for_teleport(&entity_arc, &world, position);
                world.add_entity_silent(entity_arc);
            }
        })
        .await;
}

/// The end of a ridden entity's own tick: it stays on its seat and builds no fall.
pub fn ride_tick(entity: &dyn EntityBase) {
    let Some(vehicle) = entity.get_entity().get_vehicle() else {
        return;
    };
    let base = entity.get_entity();
    base.velocity.store(Vector3::default());
    if entity.get_living_entity().is_some() {
        base.fall_distance.store(0.0);
    }
    position_rider(vehicle.as_ref(), entity);
    if let Some(mob) = entity.get_mob() {
        mob.mob_ride_tick();
    }
}

/// Vanilla `rideTick` for every rider of a root vehicle, top-down once all entities have
/// ticked, so riders in other tick islands never race their vehicle.
pub fn ride_tick_riders(vehicle: &dyn EntityBase) {
    let passengers = vehicle
        .get_entity()
        .passengers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    for passenger in passengers {
        if passenger.get_player().is_some() {
            position_rider(vehicle, passenger.as_ref());
        } else {
            ride_tick(passenger.as_ref());
        }
        ride_tick_riders(passenger.as_ref());
    }
}

fn holder_movement(entity: &dyn EntityBase) -> Vector3<f64> {
    if entity
        .get_mob()
        .is_some_and(|mob| mob.get_mob_entity().is_no_ai())
    {
        Vector3::new(0.0, 0.0, 0.0)
    } else {
        entity.known_movement()
    }
}

/// What a leash did this tick, see [`Entity::tick_leash`].
pub enum LeashTick {
    NotLeashed,
    Snapped,
    Elastic(Arc<dyn EntityBase>),
    CloseRange(Arc<dyn EntityBase>),
}

/// Represents a non-living Entity (e.g. Item, Egg, Snowball...)
#[repr(C)]
pub struct Entity {
    /// A unique identifier for the entity
    pub entity_id: i32,
    /// A persistent, unique identifier for the entity
    pub entity_uuid: uuid::Uuid,
    /// The type of entity (e.g., player, zombie, item)
    pub entity_type: &'static EntityType,
    /// The world in which the entity exists.
    /// Uses `ArcSwap` to allow atomic updates when changing dimensions.
    pub world: ArcSwap<World>,
    /// The entity's current position in the world
    pub pos: AtomicCell<Vector3<f64>>,
    /// The last known position of the entity.
    pub last_pos: AtomicCell<Vector3<f64>>,
    /// The last movement vector
    pub movement: AtomicCell<Vector3<f64>>,
    /// The entity's position rounded to the nearest block coordinates
    pub block_pos: AtomicCell<BlockPos>,
    /// When the entity last entered its entity section (see [`Entity::section_order`]).
    pub section_entry: AtomicU64,
    /// When the entity was added to its level (vanilla `EntityLookup` order, see
    /// [`Entity::enter_level`]).
    pub level_entry: AtomicU64,
    /// The section its game event listeners are registered in and the world's sequential order
    /// of that registration (vanilla `DynamicGameEventListener.lastSection`); `None` for
    /// entities without listeners.
    pub game_listener: std::sync::Mutex<Option<(Vector3<i32>, u64)>>,
    /// The block supporting the entity
    pub supporting_block_pos: AtomicCell<Option<BlockPos>>,
    /// The chunk coordinates of the entity's current position
    pub chunk_pos: AtomicCell<Vector2<i32>>,
    /// Indicates whether the entity is sneaking
    pub sneaking: AtomicBool,
    /// Indicates whether the entity is sprinting
    pub sprinting: AtomicBool,
    /// Indicates whether the entity is swimming
    pub swimming: AtomicBool,
    /// Indicates whether the entity is invisible
    pub invisible: AtomicBool,
    /// Indicates whether the entity is glowing
    pub glowing: AtomicBool,
    pub has_glowing_tag: AtomicBool,
    pub glowing_from_effect: AtomicBool,
    /// Indicates whether the entity is flying due to a fall
    pub fall_flying: AtomicBool,
    /// The entity's current velocity vector, aka knockback
    pub velocity: AtomicCell<Vector3<f64>>,
    /// Tracks a horizontal collision
    pub horizontal_collision: AtomicBool,
    pub vertical_collision: AtomicBool,
    /// Indicates whether the entity is on the ground (may not always be accurate).
    pub on_ground: AtomicBool,
    /// Indicates whether the entity is touching water
    pub touching_water: AtomicBool,
    /// Indicates the fluid height
    pub water_height: AtomicCell<f64>,
    /// Indicates whether the entity is touching lava
    pub touching_lava: AtomicBool,
    /// Indicates the fluid height
    pub lava_height: AtomicCell<f64>,
    /// The entity's yaw rotation (horizontal rotation) ← →
    pub yaw: AtomicCell<f32>,
    /// The entity's head yaw rotation (horizontal rotation of the head)
    pub head_yaw: AtomicCell<f32>,
    /// The entity's body yaw rotation (horizontal rotation of the body)
    pub body_yaw: AtomicCell<f32>,
    /// The entity's pitch rotation (vertical rotation) ↑ ↓
    pub pitch: AtomicCell<f32>,
    /// The entity's current pose (e.g., standing, sitting, swimming).
    pub pose: AtomicCell<EntityPose>,
    /// The bounding box of an entity (hitbox)
    pub bounding_box: EntityBoundingBox,
    ///The size (width and height) of the bounding box
    pub entity_dimension: AtomicCell<EntityDimensions>,
    /// Vanilla `getDefaultDimensions` when it differs from the type size (baby, slime, ...)
    default_dimensions: AtomicCell<Option<EntityDimensions>>,
    /// Vanilla `LivingEntity.getScale` (`Attributes.SCALE`). 1.0 for non-living.
    pub scale: AtomicCell<f32>,
    /// Whether this entity is invulnerable to all damage
    pub invulnerable: AtomicBool,
    /// List of damage types this entity is immune to
    pub damage_immunities: std::sync::Mutex<Vec<DamageType>>,
    // Whether the entity is immune to fire (to disable visual fire and fire damage)
    pub fire_immune: AtomicBool,
    pub fire_ticks: AtomicI32,
    pub has_visual_fire: AtomicBool,
    /// The number of ticks the entity has been frozen (in powder snow)
    /// Max is 140 ticks (7 seconds). Increases by 1/tick in powder snow, decreases by 2/tick outside.
    pub frozen_ticks: AtomicI32,
    /// Set during block-collision processing when the entity is touching powder snow.
    pub is_in_powder_snow: AtomicBool,
    /// True if the entity was in powder snow during the previous tick.
    pub was_in_powder_snow: AtomicBool,
    pub removal_reason: AtomicCell<Option<RemovalReason>>,
    /// Set when a plugin cancels damage to this entity, whoever wants to know clears it first.
    pub last_damage_cancelled: AtomicBool,
    // The passengers that entity has
    pub passengers: pumpkin_inventory::packet_lock::PacketMutex<Vec<Arc<dyn EntityBase>>>,
    /// The vehicle that entity is in
    pub vehicle: std::sync::Mutex<Option<Weak<dyn EntityBase>>>,
    /// The entity this entity is attached/leashed to (if any)
    pub leashed_to: std::sync::Mutex<Option<Weak<dyn EntityBase>>>,
    pub delayed_leash: std::sync::Mutex<Option<DelayedLeash>>,
    /// Spin a taut leash gives the leashed entity, applied to its yaw each tick.
    leash_angular_momentum: AtomicCell<f64>,
    leash_release_cancelled: AtomicBool,
    /// Cooldown before entity can mount again after dismounting
    pub riding_cooldown: AtomicI32,
    /// Vanilla `fallDistance`.
    pub fall_distance: AtomicCell<f64>,
    /// Vanilla `moveDist`, `flyDist` and `nextStep`, which pace step sounds and movement game events.
    pub move_dist: AtomicCell<f32>,
    pub fly_dist: AtomicCell<f32>,
    pub next_step: AtomicCell<f32>,
    crystal_sound_intensity: AtomicCell<f32>,
    last_crystal_sound_play_tick: AtomicI32,
    /// Vanilla `AgeableMob.age`: negative while a baby, counting up to 0.
    pub age: AtomicI32,
    /// Vanilla `tickCount`: ticks since the entity was created.
    pub tick_count: AtomicI32,

    pub current_biome: ArcSwap<&'static Biome>,
    pub last_biome_update_pos: AtomicCell<BlockPos>,

    pub portal_cooldown: AtomicU32,

    pub portal_manager: std::sync::Mutex<Option<PortalProcessor>>,
    /// Custom name for the entity
    pub custom_name: ArcSwap<Option<TextComponent>>,
    /// Indicates whether the entity's custom name is visible
    pub custom_name_visible: AtomicBool,
    pub blocks_building: bool,
    pub silent: AtomicBool,
    pub air_supply: AtomicI32,
    pub has_no_gravity: AtomicBool,
    /// Scoreboard tags attached to this entity, managed with `/tag`.
    /// Vanilla allows at most [`MAX_SCOREBOARD_TAGS`] tags per entity.
    pub scoreboard_tags: std::sync::Mutex<HashSet<String>>,
    /// The data send in the Entity Spawn packet
    pub data: AtomicI32,
    /// Stores entity boolean flags (on fire, sneaking, invisible, glowing, etc.)
    pub flags: std::sync::atomic::AtomicI8,
    /// Stores Bedrock-specific entity boolean flags (bit 0-63)
    pub bedrock_flags: std::sync::atomic::AtomicI64,
    /// Stores more Bedrock-specific entity boolean flags (bit 0-63)
    pub bedrock_flags_two: std::sync::atomic::AtomicI64,
    /// If true, the entity bypasses physics, collisions, and block effects (e.g. spectator, markers, display entities)
    pub no_physics: AtomicBool,
    /// Vanilla `firstTick`: true until the first base tick has run.
    pub first_tick: AtomicBool,
    pub synched_data: synched_entity_data::SynchedEntityData,
    /// Multiplies movement for one tick before being reset
    pub movement_multiplier: AtomicCell<Vector3<f64>>,
    /// Vanilla `pistonDeltas`: how far pistons moved the entity at this game time.
    piston_deltas: AtomicCell<(i64, Vector3<f64>)>,
    /// Vanilla `needsSync`: tracker resyncs position and velocity of entities
    pub velocity_dirty: AtomicBool,
    /// Vanilla `requiresPrecisePosition`: forces absolute position syncs instead of delta move packets.
    pub requires_precise_position: AtomicBool,
    /// velocity goes to the own client
    pub sync_velocity: AtomicBool,
    /// Unsent entity pushes on a player. Bedrock clients don't predict them, so they stay
    /// pending at full size until `SetActorMotion` can layer them on the last client delta.
    pub push_impulse: AtomicCell<Vector3<f64>>,
    /// Set when an Entity is to be removed but could still be referenced
    pub removed: AtomicBool,
    /// The last sent yaw value (encoded as u8) for change detection
    pub last_sent_yaw: AtomicU8,
    /// The last sent pitch value (encoded as u8) for change detection
    pub last_sent_pitch: AtomicU8,
    /// Delta base of the move packets. Vanilla `ServerEntity.positionCodec`.
    pub last_sent_pos: AtomicCell<Vector3<f64>>,
    /// Cache for the last sent head yaw byte
    pub last_sent_head_yaw: AtomicU8,
    /// Velocity last put on the wire. Vanilla `ServerEntity.lastSentMovement`.
    pub last_sent_velocity: AtomicCell<Vector3<f64>>,
    /// Persistent custom data container for plugins
    pub custom_data: std::sync::Mutex<NbtCompound>,
    /// Saved tags that nothing here understands, such as the ones of Paper. Saved again as they were.
    pub(crate) unread_tags: std::sync::OnceLock<NbtCompound>,
    /// What Bukkit plugins keep in the entity.
    pub bukkit_values: std::sync::Mutex<NbtCompound>,
    /// The region whose turn runs this entity now (0: none). Taken by a compare-and-swap before
    /// a region-scope turn, so two regions never run one entity at once (FINAL §3.6).
    pub region_busy: std::sync::atomic::AtomicU64,
    /// The clock this entity's tick stamps count in; 0 is the world clock (FINAL §3.8). A
    /// region turn moves the stamps onto the region's clock first ([`stamps::adopt_clock`]).
    pub clock: AtomicU32,
    /// The lockstep pass in which this entity last had each kind of region-scope turn
    /// ([`crate::world::tick_scope::TurnPhase`]), so an entity that moves into a region that ticks
    /// later in the same pass does not get a second turn of that kind (0: never).
    pub region_turns: [std::sync::atomic::AtomicU64; 5],
}

/// Vanilla `SectionPos.asLong` of the section holding `pos`.
#[must_use]
pub const fn section_key(pos: BlockPos) -> i64 {
    let x = (pos.0.x >> 4) as i64;
    let y = (pos.0.y >> 4) as i64;
    let z = (pos.0.z >> 4) as i64;
    ((x & 0x3F_FFFF) << 42) | (y & 0xF_FFFF) | ((z & 0x3F_FFFF) << 20)
}

/// Entity bounds that keep the world's spatial queries current when written.
pub struct EntityBoundingBox {
    value: AtomicCell<BoundingBox>,
    index: std::sync::RwLock<std::sync::Weak<crate::world::EntityIndex>>,
    is_player: bool,
    entity_id: i32,
    /// An item or a vehicle that may carry a container: hoppers look for these, so a sleeping
    /// hopper wakes when one comes near (`pumpkin_util::lith::stamps`).
    seen_by_hoppers: bool,
}

impl EntityBoundingBox {
    fn new(world: &World, entity_id: i32, entity_type: &EntityType, bounds: BoundingBox) -> Self {
        Self {
            value: AtomicCell::new(bounds),
            index: std::sync::RwLock::new(Arc::downgrade(&world.entity_index)),
            is_player: entity_type == &EntityType::PLAYER,
            entity_id,
            seen_by_hoppers: Self::seen_by_hoppers(entity_type),
        }
    }

    /// Item entities and every boat and minecart: what `HopperBlockEntity` picks up or finds
    /// as a container.
    fn seen_by_hoppers(entity_type: &EntityType) -> bool {
        let name = entity_type.resource_name;
        entity_type == &EntityType::ITEM
            || name.contains("minecart")
            || name.contains("boat")
            || name.contains("raft")
    }

    /// Stamps the blocks the box overlaps, for sleeping hoppers (also when the entity is added
    /// to a world).
    pub fn stamp_for_sleepers(&self) {
        if self.seen_by_hoppers {
            let bounds = self.value.load();
            pumpkin_util::lith::stamps::bump_box(
                [bounds.min.x, bounds.min.y, bounds.min.z],
                [bounds.max.x, bounds.max.y, bounds.max.z],
            );
        }
    }

    /// Returns the current bounds.
    #[must_use]
    pub fn load(&self) -> BoundingBox {
        self.value.load()
    }

    /// Publishes bounds and their spatial index membership together.
    pub fn store(&self, bounds: BoundingBox) {
        let index = self
            .index
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = index.upgrade() {
            if self.is_player {
                index.set_player_bounds(self.entity_id, &self.value, bounds);
            } else {
                index.set_bounds(self.entity_id, &self.value, bounds);
            }
        } else {
            self.value.store(bounds);
        }
        // After the store: a hopper that sees the stamp also finds the entity there.
        self.stamp_for_sleepers();
    }

    fn set_index(&self, index: &Arc<crate::world::EntityIndex>) {
        let mut owner = self
            .index
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *owner = Arc::downgrade(index);
        if self.is_player {
            index.set_player_bounds(self.entity_id, &self.value, self.value.load());
        } else {
            index.set_bounds(self.entity_id, &self.value, self.value.load());
        }
    }
}

/// Result of `Entity::collide`.
pub(crate) struct Collision {
    /// Movement left after the blocks.
    pub movement: Vector3<f64>,
    /// Block landed on.
    pub supporting: Option<BlockPos>,
    /// A wall stopped X or Z.
    pub horizontal: bool,
    /// A block stopped Y.
    pub vertical: bool,
}

impl Collision {
    const fn free(movement: Vector3<f64>) -> Self {
        Self {
            movement,
            supporting: None,
            horizontal: false,
            vertical: false,
        }
    }
}

impl Entity {
    #[must_use]
    pub fn get_server(&self) -> Option<std::sync::Arc<Server>> {
        self.world.load().server.upgrade()
    }

    #[must_use]
    pub fn resolve_dynamic_raw_id(
        &self,
        registry: &str,
        name: &str,
        static_fallback: impl FnOnce(&str) -> Option<u32>,
    ) -> Option<u32> {
        self.get_server()
            .and_then(|s| {
                s.datapack_manager
                    .get_dynamic_registry_raw_id(registry, name)
            })
            .or_else(|| static_fallback(name))
    }

    #[must_use]
    pub fn resolve_dynamic_entry_id(
        &self,
        registry: &str,
        raw_id: u32,
        static_fallback: impl FnOnce(u32) -> String,
    ) -> String {
        self.get_server()
            .and_then(|s| {
                s.datapack_manager
                    .get_dynamic_registry_entry_id(registry, raw_id)
            })
            .unwrap_or_else(|| static_fallback(raw_id))
    }

    pub fn new(
        world: Arc<World>,
        position: Vector3<f64>,
        entity_type: &'static EntityType,
    ) -> Self {
        Self::from_uuid(Uuid::new_v4(), world, position, entity_type)
    }

    pub fn reserve_ids(count: i32) -> i32 {
        CURRENT_ID.fetch_add(count, Relaxed)
    }

    pub fn from_uuid(
        entity_uuid: uuid::Uuid,
        world: Arc<World>,
        position: Vector3<f64>,
        entity_type: &'static EntityType,
    ) -> Self {
        // An ender dragon takes its id and the next 8 for its parts in one step (vanilla
        // `ENTITY_COUNTER.getAndAdd(subEntities.length + 1)`), so no entity created on another
        // thread at the same time can take a part's id.
        let ids = if entity_type == &EntityType::ENDER_DRAGON {
            9
        } else {
            1
        };
        Self::from_uuid_with_id(
            CURRENT_ID.fetch_add(ids, Relaxed),
            entity_uuid,
            world,
            position,
            entity_type,
        )
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one line per field of the struct literal"
    )]
    pub fn from_uuid_with_id(
        entity_id: i32,
        entity_uuid: uuid::Uuid,
        world: Arc<World>,
        position: Vector3<f64>,
        entity_type: &'static EntityType,
    ) -> Self {
        let floor_x = position.x.floor() as i32;
        let floor_y = position.y.floor() as i32;
        let floor_z = position.z.floor() as i32;

        let bounding_box_size = Self::type_dimensions(entity_type);

        let current_biome = world
            .level
            .get_rough_biome(&BlockPos::new(floor_x, floor_y, floor_z));

        let bounding_box = EntityBoundingBox::new(
            &world,
            entity_id,
            entity_type,
            Self::make_bounding_box(entity_type, position, &bounding_box_size),
        );

        let clock = stamps::initial_clock(&world);

        Self {
            entity_id,
            entity_uuid,
            entity_type,
            on_ground: AtomicBool::new(false),
            touching_water: AtomicBool::new(false),
            water_height: AtomicCell::new(0.0),
            touching_lava: AtomicBool::new(false),
            lava_height: AtomicCell::new(0.0),
            horizontal_collision: AtomicBool::new(false),
            vertical_collision: AtomicBool::new(false),
            pos: AtomicCell::new(position),
            last_pos: AtomicCell::new(position),
            movement: AtomicCell::new(Vector3::default()),
            block_pos: AtomicCell::new(BlockPos(Vector3::new(floor_x, floor_y, floor_z))),
            section_entry: AtomicU64::new(world.level.next_sequential_order()),
            level_entry: AtomicU64::new(0),
            game_listener: std::sync::Mutex::new(None),
            supporting_block_pos: AtomicCell::new(None),
            chunk_pos: AtomicCell::new(Vector2::new(
                get_section_cord(floor_x),
                get_section_cord(floor_z),
            )),
            sneaking: AtomicBool::new(false),
            swimming: AtomicBool::new(false),
            invisible: AtomicBool::new(false),
            glowing: AtomicBool::new(false),
            has_glowing_tag: AtomicBool::new(false),
            glowing_from_effect: AtomicBool::new(false),
            world: ArcSwap::new(world),
            sprinting: AtomicBool::new(false),
            fall_flying: AtomicBool::new(false),
            yaw: AtomicCell::new(0.0),
            head_yaw: AtomicCell::new(0.0),
            body_yaw: AtomicCell::new(0.0),
            pitch: AtomicCell::new(0.0),
            velocity: AtomicCell::new(Vector3::new(0.0, 0.0, 0.0)),
            pose: AtomicCell::new(EntityPose::Standing),
            bounding_box,
            entity_dimension: AtomicCell::new(bounding_box_size),
            default_dimensions: AtomicCell::new(None),
            scale: AtomicCell::new(1.0),
            invulnerable: AtomicBool::new(false),
            damage_immunities: std::sync::Mutex::new(Vec::new()),
            data: AtomicI32::new(0),
            flags: std::sync::atomic::AtomicI8::new(0),
            bedrock_flags: std::sync::atomic::AtomicI64::new(0),
            bedrock_flags_two: std::sync::atomic::AtomicI64::new(0),
            fire_immune: AtomicBool::new(false),
            fire_ticks: AtomicI32::new(-1),
            has_visual_fire: AtomicBool::new(false),
            frozen_ticks: AtomicI32::new(0),
            is_in_powder_snow: AtomicBool::new(false),
            was_in_powder_snow: AtomicBool::new(false),
            removal_reason: AtomicCell::new(None),
            last_damage_cancelled: AtomicBool::new(false),
            passengers: pumpkin_inventory::packet_lock::PacketMutex::new(Vec::new()),
            vehicle: std::sync::Mutex::new(None),
            leashed_to: std::sync::Mutex::new(None),
            delayed_leash: std::sync::Mutex::new(None),
            leash_angular_momentum: AtomicCell::new(0.0),
            leash_release_cancelled: AtomicBool::new(false),

            riding_cooldown: AtomicI32::new(0),
            fall_distance: AtomicCell::new(0.0),
            move_dist: AtomicCell::new(0.0),
            fly_dist: AtomicCell::new(0.0),
            next_step: AtomicCell::new(1.0),
            crystal_sound_intensity: AtomicCell::new(0.0),
            last_crystal_sound_play_tick: AtomicI32::new(0),
            age: AtomicI32::new(0),
            tick_count: AtomicI32::new(0),
            current_biome: ArcSwap::new(Arc::new(current_biome)),
            last_biome_update_pos: AtomicCell::new(BlockPos::new(floor_x, floor_y, floor_z)),
            portal_cooldown: AtomicU32::new(0),
            portal_manager: std::sync::Mutex::new(None),
            custom_name: ArcSwap::new(Arc::new(None)),
            custom_name_visible: AtomicBool::new(false),
            blocks_building: false,
            silent: AtomicBool::new(false),
            air_supply: AtomicI32::new(breath::MAX_AIR),
            has_no_gravity: AtomicBool::new(false),
            scoreboard_tags: std::sync::Mutex::new(HashSet::new()),
            no_physics: AtomicBool::new(false),
            first_tick: AtomicBool::new(true),
            synched_data: synched_entity_data::SynchedEntityData::new(),
            movement_multiplier: AtomicCell::new(Vector3::default()),
            piston_deltas: AtomicCell::new((0, Vector3::default())),
            velocity_dirty: AtomicBool::new(true),
            requires_precise_position: AtomicBool::new(false),
            sync_velocity: AtomicBool::new(false),
            push_impulse: AtomicCell::new(Vector3::default()),
            removed: AtomicBool::new(false),
            last_sent_yaw: AtomicU8::new(0),
            last_sent_pitch: AtomicU8::new(0),
            last_sent_head_yaw: AtomicU8::new(0),
            last_sent_pos: AtomicCell::new(position),
            last_sent_velocity: AtomicCell::new(Vector3::default()),
            custom_data: std::sync::Mutex::new(NbtCompound::new()),
            unread_tags: std::sync::OnceLock::new(),
            bukkit_values: std::sync::Mutex::new(NbtCompound::new()),
            region_busy: std::sync::atomic::AtomicU64::new(0),
            clock: AtomicU32::new(clock),
            region_turns: Default::default(),
        }
    }

    pub fn add_velocity(&self, velocity: Vector3<f64>) {
        self.set_velocity(self.velocity.load() + velocity);
    }

    pub fn set_velocity(&self, velocity: Vector3<f64>) {
        self.velocity.store(velocity);
        self.send_velocity();
    }

    /// Updates the world reference for this entity.
    /// Called when the entity changes dimensions (e.g., through a nether portal).
    pub fn set_world(&self, world: Arc<World>) {
        let block_pos = self.block_pos.load();
        let biome = world.level.get_rough_biome(&block_pos);
        self.current_biome.store(Arc::new(biome));
        self.last_biome_update_pos.store(block_pos);
        self.bounding_box.set_index(&world.entity_index);
        self.world.store(world);
        // Vanilla adds an entity that changes dimension last to its section in the new level
        // (`addDuringTeleport`, or the copy a portal makes).
        self.enter_level();
    }

    fn init_bedrock_flags(&self) {
        if self.bedrock_flags.load(Ordering::Relaxed) == 0 {
            self.bedrock_flags.fetch_or(
                (1i64 << entity_data_flag::HAS_GRAVITY)
                    | (1i64 << entity_data_flag::CLIMB)
                    | (1i64 << entity_data_flag::HAS_COLLISION)
                    | (1i64 << entity_data_flag::BREATHING),
                Ordering::Relaxed,
            );
        }
    }

    pub fn bedrock_metadata(&self) -> SyncedActorDataList {
        self.init_bedrock_flags();

        let mut metadata = SyncedActorDataList::new();
        let dimension = self.entity_dimension.load();
        metadata.set(
            entity_data_key::WIDTH,
            MetadataValue::Float(dimension.width),
        );
        metadata.set(
            entity_data_key::HEIGHT,
            MetadataValue::Float(dimension.height),
        );
        let is_baby = self.age.load(Relaxed) < 0;
        metadata.set(
            entity_data_key::SCALE,
            MetadataValue::Float(if is_baby { 0.5 } else { 1.0 }),
        );
        metadata.set(
            entity_data_key::FLAGS,
            MetadataValue::Int64(self.bedrock_flags.load(Ordering::Relaxed)),
        );
        metadata.set(
            entity_data_key::FLAGS_TWO,
            MetadataValue::Int64(self.bedrock_flags_two.load(Ordering::Relaxed)),
        );
        if is_baby {
            metadata.set_flag(entity_data_key::FLAGS, entity_data_flag::BABY as u8, true);
        }
        if self.silent.load(Relaxed) {
            metadata.set_flag(entity_data_key::FLAGS, entity_data_flag::SILENT as u8, true);
        }
        if self.has_no_gravity.load(Relaxed) {
            metadata.set_flag(
                entity_data_key::FLAGS,
                entity_data_flag::HAS_GRAVITY as u8,
                false,
            );
        }
        if self.has_vehicle() {
            metadata.set_flag(entity_data_key::FLAGS, entity_data_flag::RIDING as u8, true);
        }
        if let Ok(leash_guard) = self.leashed_to.try_lock()
            && let Some(holder) = leash_guard.as_ref().and_then(Weak::upgrade)
        {
            metadata.set(
                entity_data_key::LEASH_HOLDER,
                MetadataValue::Int64(i64::from(holder.get_entity().entity_id)),
            );
            metadata.set_flag(
                entity_data_key::FLAGS,
                entity_data_flag::LEASHED as u8,
                true,
            );
        }

        if let Some(name) = &**self.custom_name.load() {
            metadata.set(
                entity_data_key::NAME,
                MetadataValue::String(name.clone().get_text()),
            );
            if self.custom_name_visible.load(Ordering::Relaxed) {
                metadata.set_flag(
                    entity_data_key::FLAGS,
                    entity_data_flag::SHOW_NAME as u8,
                    true,
                );
                metadata.set_flag(
                    entity_data_key::FLAGS,
                    entity_data_flag::ALWAYS_SHOW_NAME as u8,
                    true,
                );
            }
        }

        metadata
    }

    #[must_use]
    pub fn bedrock_actor_links(&self) -> Vec<pumpkin_protocol::bedrock::client::common::ActorLink> {
        let Ok(passengers) = self.passengers.try_lock() else {
            return Vec::new();
        };
        passengers
            .iter()
            .enumerate()
            .map(
                |(idx, p)| pumpkin_protocol::bedrock::client::common::ActorLink {
                    ridden_unique_id: VarLong(i64::from(self.entity_id)),
                    rider_unique_id: VarLong(i64::from(p.get_entity().entity_id)),
                    link_type: if idx == 0 { 1 } else { 2 },
                    immediate: true,
                    rider_initiated: false,
                    vehicle_angular_velocity: 0.0,
                },
            )
            .collect()
    }

    /// One block of walking past the current distance.
    #[must_use]
    pub fn default_next_step(&self) -> f32 {
        (self.move_dist.load() as i32 + 1) as f32
    }

    /// The type's baby size for babies, its adult size otherwise.
    #[must_use]
    pub fn age_dimensions(entity_type: &EntityType, baby: bool) -> EntityDimensions {
        entity_type
            .baby_dimensions
            .filter(|_| baby)
            .unwrap_or_else(|| Self::type_dimensions(entity_type))
    }

    /// The type's default size, vanilla `EntityType.getDimensions`.
    #[must_use]
    pub const fn type_dimensions(entity_type: &EntityType) -> EntityDimensions {
        EntityDimensions {
            width: entity_type.dimension[0],
            height: entity_type.dimension[1],
            eye_height: entity_type.eye_height,
        }
    }

    /// Vanilla `makeBoundingBox`: wind charges sit 0.15 below their position.
    #[must_use]
    pub fn make_bounding_box(
        entity_type: &EntityType,
        position: Vector3<f64>,
        dimensions: &EntityDimensions,
    ) -> BoundingBox {
        let offset = if entity_type == &EntityType::WIND_CHARGE
            || entity_type == &EntityType::BREEZE_WIND_CHARGE
        {
            f64::from(0.15f32)
        } else {
            0.0
        };
        BoundingBox::new_from_pos(position.x, position.y - offset, position.z, dimensions)
    }

    /// Sets the entity's growth age. Negative values indicate that the entity is a baby.
    pub fn set_age(&self, age: i32) {
        let old_age = self.age.swap(age, Relaxed);
        if (old_age < 0) != (age < 0) {
            self.refresh_dimensions();
        }
    }

    /// Adds a scoreboard tag to this entity.
    ///
    /// Returns `false` if the entity already has the tag or already carries
    /// [`MAX_SCOREBOARD_TAGS`] tags.
    pub fn add_scoreboard_tag(&self, tag: &str) -> bool {
        let mut tags = self
            .scoreboard_tags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tags.len() < MAX_SCOREBOARD_TAGS && tags.insert(tag.to_owned())
    }

    /// Removes a scoreboard tag from this entity.
    ///
    /// Returns `false` if the entity did not have the tag.
    pub fn remove_scoreboard_tag(&self, tag: &str) -> bool {
        self.scoreboard_tags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(tag)
    }

    /// Sets a custom name for the entity, typically used with nametags
    pub fn set_custom_name(&self, name: TextComponent) {
        self.custom_name.store(Arc::new(Some(name.clone())));
        let mut bedrock_meta = SyncedActorDataList::new();
        bedrock_meta.set(
            entity_data_key::NAME,
            MetadataValue::String(name.clone().get_text()),
        );
        let visible = self.custom_name_visible.load(Ordering::Relaxed);
        bedrock_meta.set_flag(
            entity_data_key::FLAGS,
            entity_data_flag::SHOW_NAME as u8,
            visible,
        );
        bedrock_meta.set_flag(
            entity_data_key::FLAGS,
            entity_data_flag::ALWAYS_SHOW_NAME as u8,
            visible,
        );
        self.set_synced_data(tracked_data::entity::DATA_CUSTOM_NAME, Some(name));
        self.send_bedrock_actor_data(&bedrock_meta);
    }

    pub fn clear_custom_name(&self) {
        if self.custom_name.load().is_none() {
            return;
        }
        self.custom_name.store(Arc::new(None));
        let mut bedrock_meta = SyncedActorDataList::new();
        bedrock_meta.set(entity_data_key::NAME, MetadataValue::String(String::new()));
        self.set_synced_data(
            tracked_data::entity::DATA_CUSTOM_NAME,
            None::<TextComponent>,
        );
        self.send_bedrock_actor_data(&bedrock_meta);
    }

    pub fn set_custom_name_visible(&self, visible: bool) {
        self.custom_name_visible.store(visible, Ordering::Relaxed);
        let mut bedrock_meta = SyncedActorDataList::new();
        if let Some(name) = &**self.custom_name.load() {
            bedrock_meta.set(
                entity_data_key::NAME,
                MetadataValue::String(name.clone().get_text()),
            );
        }
        bedrock_meta.set_flag(
            entity_data_key::FLAGS,
            entity_data_flag::SHOW_NAME as u8,
            visible,
        );
        bedrock_meta.set_flag(
            entity_data_key::FLAGS,
            entity_data_flag::ALWAYS_SHOW_NAME as u8,
            visible,
        );
        self.set_synced_data(tracked_data::entity::DATA_CUSTOM_NAME_VISIBLE, visible);
        self.send_bedrock_actor_data(&bedrock_meta);
    }

    pub fn set_air_supply(&self, mut air: i32) {
        if air == self.air_supply.load(Relaxed) {
            return;
        }
        if let Some(server) = self.world.load().server.upgrade() {
            let mut event =
                crate::plugin::api::events::entity::entity_air_change::EntityAirChangeEvent::new(
                    self.entity_id,
                    air,
                );
            event = server.plugin_manager.fire_blocking(&server, event);
            if event.cancelled {
                return;
            }
            air = event.amount;
        }
        self.air_supply.store(air, Relaxed);
        self.set_synced_data(tracked_data::entity::DATA_AIR_SUPPLY_ID, VarInt(air));
    }

    pub fn is_silent(&self) -> bool {
        self.silent.load(Ordering::Relaxed)
    }

    pub fn set_silent(&self, silent: bool) {
        self.silent.store(silent, Ordering::Relaxed);
        self.set_synced_data(tracked_data::entity::DATA_SILENT, silent);
    }

    pub fn has_no_gravity(&self) -> bool {
        self.has_no_gravity.load(Ordering::Relaxed)
    }

    pub fn set_has_no_gravity(&self, no_gravity: bool) {
        self.has_no_gravity.store(no_gravity, Ordering::Relaxed);
        self.set_synced_data(tracked_data::entity::DATA_NO_GRAVITY, no_gravity);
    }

    /// Vanilla `hurtMarked` path: immediate, to watchers and self. A player's goes through
    /// `PlayerVelocityEvent`.
    pub fn send_velocity(&self) {
        if self.entity_type == &EntityType::PLAYER
            && let Some(player) = self.world.load().get_player_by_id(self.entity_id)
        {
            player.send_hurt_velocity();
            return;
        }
        self.send_velocity_to_watchers();
    }

    /// watchers only: Own client predicts its pushes.
    pub fn send_velocity_to_watchers(&self) {
        let velocity = self.velocity.load();
        self.last_sent_velocity.store(velocity);
        self.world.load().send_to_tracking_players_editioned(
            self,
            &CEntityVelocity::new(self.entity_id.into(), velocity),
            &CSetActorMotion {
                target_runtime_id: VarULong(self.entity_id as u64),
                motion: velocity.to_f32_lossy(),
                tick: VarULong(0),
            },
        );
    }

    /// Vanilla `sendChanges`: motion moved by more than 1e-7 since the last send, or just stopped.
    #[must_use]
    pub fn velocity_changed_since_sent(&self) -> bool {
        let velocity = self.velocity.load();
        let diff = (velocity - self.last_sent_velocity.load()).length_squared();
        diff > 1.0e-7 || (diff > 0.0 && velocity.length_squared() == 0.0)
    }

    /// next fuse velocity send includes self
    pub fn mark_hurt(&self) {
        self.sync_velocity.store(true, Ordering::SeqCst);
    }

    /// Vanilla `LivingEntity.getDimensions`: the pose size from data, else the scaled default.
    #[must_use]
    pub fn get_dimensions(&self, pose: EntityPose) -> EntityDimensions {
        let baby = self.age.load(Relaxed) < 0;
        if let Some(pose_dimensions) = self.entity_type.pose_dimensions(pose, baby) {
            // Vanilla `SLEEPING_DIMENSIONS` is fixed, so it ignores the scale
            if pose == EntityPose::Sleeping {
                return pose_dimensions.dimensions;
            }
            return pose_dimensions.dimensions.scale(self.scale.load());
        }
        let default = self
            .default_dimensions
            .load()
            .unwrap_or_else(|| Self::age_dimensions(self.entity_type, baby));
        // Vanilla `Warden.getDefaultDimensions`: fixed 1 high while in the ground, unscaled
        if self.entity_type == &EntityType::WARDEN
            && matches!(pose, EntityPose::Digging | EntityPose::Emerging)
        {
            return EntityDimensions::new(default.width, 1.0, 0.85);
        }
        default.scale(self.scale.load())
    }

    /// Vanilla `getEyeHeight`: of the current size, which follows the pose
    pub fn get_eye_height(&self) -> f64 {
        f64::from(self.entity_dimension.load().eye_height)
    }

    /// The entity is added to (the end of) its entity section: on world add and on section change.
    /// The entry takes the next sequential order of the world (the turn of the entity ticking in
    /// parallel islands), so entries keep vanilla's one-thread order.
    pub fn enter_section(&self) {
        let order = self.world.load().level.next_sequential_order();
        self.section_entry.store(order, Relaxed);
    }

    /// The entity is added to its level: the end of its entity section and the end of the
    /// level's `EntityLookup` (vanilla `addNewEntity`, `addDuringTeleport`, a respawned player).
    /// Searches without a box (`ServerLevel.getEntities(EntityTypeTest, ...)`) follow this order
    /// with the players among the other entities.
    pub fn enter_level(&self) {
        self.enter_section();
        self.level_entry
            .store(self.section_entry.load(Relaxed), Relaxed);
    }

    /// Vanilla `DynamicGameEventListener.add` at `onTrackingStart`: the entity's game event
    /// listeners (at its eyes, as all entity listeners are) register in their section now.
    pub fn register_game_listener(&self) {
        let section = pumpkin_util::math::position::chunk_section_from_pos(&BlockPos::floored_v(
            self.get_eye_pos(),
        ));
        *self
            .game_listener
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((section, self.level_entry.load(Relaxed)));
    }

    /// Vanilla `DynamicGameEventListener.move` at `onSectionChange`: the listeners register
    /// again, last, only if their own section changed.
    fn move_game_listener(&self) {
        let mut slot = self
            .game_listener
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((registered, _)) = *slot else {
            return;
        };
        let section = pumpkin_util::math::position::chunk_section_from_pos(&BlockPos::floored_v(
            self.get_eye_pos(),
        ));
        if section != registered {
            *slot = Some((section, self.section_entry.load(Relaxed)));
        }
    }

    /// The order vanilla's `EntitySectionStorage` gives box queries: sections by
    /// `SectionPos.asLong` (per x ascending, then the packed z and y as unsigned values), and in a
    /// section the order the entities entered it.
    #[must_use]
    pub fn section_order(&self) -> (i64, u64) {
        (
            section_key(self.block_pos.load()),
            self.section_entry.load(Relaxed),
        )
    }

    /// Updates the entity's position, block position, and chunk position.
    ///
    /// This function calculates the new position, block position, and chunk position based on the provided coordinates. If any of these values change, the corresponding fields are updated.
    pub fn set_pos(&self, new_position: Vector3<f64>) {
        let pos = self.pos.load();
        if pos != new_position {
            if crate::server::regions::access::regions_active() {
                // S8: a chain borrows the entity's region and the destination before it stores
                // anything of the move (one relaxed load in `global`).
                self.world
                    .load()
                    .borrow_entity_move_for_chain(self.chunk_pos.load(), new_position);
            }
            self.pos.store(new_position);
            self.bounding_box.store(Self::make_bounding_box(
                self.entity_type,
                new_position,
                &self.entity_dimension.load(),
            ));

            let floor_x = new_position.x.floor() as i32;
            let floor_y = new_position.y.floor() as i32;
            let floor_z = new_position.z.floor() as i32;

            let block_pos = self.block_pos.load();
            let block_pos_vec = block_pos.0;
            if floor_x != block_pos_vec.x
                || floor_y != block_pos_vec.y
                || floor_z != block_pos_vec.z
            {
                let new_block_pos = Vector3::new(floor_x, floor_y, floor_z);
                let new_bp = BlockPos(new_block_pos);
                if section_key(block_pos) != section_key(new_bp) {
                    // Vanilla `EntityCallbacks.onMove`: the entity leaves its section and is
                    // added last to the new one.
                    self.enter_section();
                    self.move_game_listener();
                }
                self.block_pos.store(new_bp);

                let world = self.world.load();
                let biome = world.level.get_rough_biome(&new_bp);
                self.current_biome.store(Arc::new(biome));
                self.last_biome_update_pos.store(new_bp);

                let chunk_pos = self.chunk_pos.load();
                if get_section_cord(floor_x) != chunk_pos.x
                    || get_section_cord(floor_z) != chunk_pos.y
                {
                    let new_chunk = Vector2::new(
                        get_section_cord(new_block_pos.x),
                        get_section_cord(new_block_pos.z),
                    );
                    self.chunk_pos.store(new_chunk);
                    // FINAL §6: only the entity's owner (the owner of the chunk it left) moves
                    // it while the regions tick; the new chunk may be another region's (owner
                    // flips with the chunk, §3.11). Checked after the store, so a reported
                    // violation never leaves `pos` and `chunk_pos` apart.
                    world.assert_entity_move(self, chunk_pos);
                }
            }
            if pos.squared_distance_to_vec(&new_position) > 4.0 {
                crate::entity::ai::brain::sensing::shared_queries::note_jump(self);
            }
        }
    }

    /// Returns entity rotation as vector
    pub fn rotation(&self) -> Vector3<f32> {
        let pitch_rad = self.pitch.load().to_radians();
        let yaw_rad = -self.yaw.load().to_radians();

        let cos_yaw = yaw_rad.cos();
        let sin_yaw = yaw_rad.sin();
        let cos_pitch = pitch_rad.cos();
        let sin_pitch = pitch_rad.sin();

        Vector3::new(sin_yaw * cos_pitch, -sin_pitch, cos_yaw * cos_pitch)
    }

    /// Changes this entity's pitch and yaw to look at target
    pub fn look_at(&self, target: Vector3<f64>) {
        let position = self.pos.load();
        let delta = target.sub(&position);
        let root = delta.x.hypot(delta.z);
        let pitch = wrap_degrees((-delta.y.atan2(root) as f32).to_degrees());
        let yaw = wrap_degrees((delta.z.atan2(delta.x) as f32).to_degrees() - 90.0);
        self.pitch.store(pitch);
        self.yaw.store(yaw);
    }

    /// Vanilla `getDimensionChangingDelay`.
    fn default_portal_cooldown(&self) -> u32 {
        let first_passenger_is_player = self
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .first()
            .is_some_and(|passenger| passenger.get_player().is_some());
        portal_delay::dimension_changing_delay(self.entity_type, first_passenger_is_player)
    }

    #[must_use]
    pub fn root_vehicle_id(&self) -> i32 {
        let mut id = self.entity_id;
        let mut vehicle = self.get_vehicle();
        while let Some(current) = vehicle {
            id = current.get_entity().entity_id;
            vehicle = current.get_entity().get_vehicle();
        }
        id
    }

    /// Returns the block position of the block the (non-player) entity is standing on, if any.
    pub fn get_supporting_block_pos(&self) -> Option<BlockPos> {
        // Check if the entity is on the ground
        if !self.on_ground.load(Ordering::Relaxed) {
            return None;
        }

        self.supporting_block_pos.load()
    }

    /// Block collisions, then stepping up. With `border`, the world border collides as well
    /// (Moonrise `getCollisionsForBlocksOrWorldBorder`, for the move and for the step up).
    #[expect(clippy::float_cmp)]
    fn adjust_movement_with_border(
        &self,
        movement: Vector3<f64>,
        caller: &dyn EntityBase,
        border: bool,
        compact_mob: bool,
    ) -> Vector3<f64> {
        let was_on_ground = self.on_ground.load(Ordering::SeqCst);
        let bounding_box = self.bounding_box.load();
        let nearby = |max_up_step: f32| {
            self.entity_colliders(
                &bounding_box
                    .stretch(movement)
                    .expand_towards(0.0, f64::from(max_up_step), 0.0)
                    .expand_all(1.0e-7),
                caller,
                compact_mob,
            )
        };
        // A purely vertical move cannot trigger a step up. Keep the full
        // query for the border path, riders' client moves and non-mobs.
        if !border
            && was_on_ground
            && movement.x == 0.0
            && movement.z == 0.0
            && movement.y <= 0.0
            && pumpkin_util::lith::LIVING_REST_FAST_PATH.on()
            && caller.get_mob().is_some()
        {
            return self.collide_grounded_vertical(movement, caller, || {
                nearby(Self::max_up_step(caller))
            });
        }
        let max_up_step = Self::max_up_step(caller);
        let entity_colliders = nearby(max_up_step);
        let border_boxes = |area: &BoundingBox| -> Vec<BoundingBox> {
            if !border {
                return Vec::new();
            }
            let world = self.world.load();
            let border = world
                .worldborder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if border.collides_at(self.pos.load(), area) {
                border.collision_boxes().to_vec()
            } else {
                Vec::new()
            }
        };
        let first_border = border_boxes(&bounding_box.stretch(movement));
        let movement_step = if first_border.is_empty() {
            self.collide_bounding_box(movement, caller, &entity_colliders)
        } else {
            let mut colliders = entity_colliders.clone();
            colliders.extend(first_border);
            self.collide_bounding_box(movement, caller, &colliders)
        };

        let horizontal_collision = movement.x != movement_step.x || movement.z != movement_step.z;
        let on_ground_after_collision = movement.y != movement_step.y && movement.y < 0.0;
        if max_up_step <= 0.0
            || !(on_ground_after_collision || was_on_ground)
            || !horizontal_collision
        {
            return movement_step;
        }

        #[cfg(test)]
        let _probe = crate::world::probe::span("mv.adj.step_up");
        let grounded_box = if on_ground_after_collision {
            bounding_box.shift(Vector3::new(0.0, movement_step.y, 0.0))
        } else {
            bounding_box
        };
        let mut step_up_box =
            grounded_box.expand_towards(movement.x, f64::from(max_up_step), movement.z);
        if !on_ground_after_collision {
            step_up_box = step_up_box.expand_towards(0.0, f64::from(-1.0E-5f32), 0.0);
        }
        let (mut colliders, _) = self.world.load().get_block_collisions(step_up_box, caller);
        colliders.extend(entity_colliders.iter().copied());
        colliders.extend(border_boxes(&step_up_box));

        for step_height in Self::candidate_step_up_heights(
            &grounded_box,
            &colliders,
            max_up_step,
            movement_step.y as f32,
        ) {
            let step_from_ground = Self::collide_with_boxes(
                Vector3::new(movement.x, f64::from(step_height), movement.z),
                grounded_box,
                &colliders,
            );
            if step_from_ground.horizontal_length_squared()
                > movement_step.horizontal_length_squared()
            {
                let distance_to_ground = bounding_box.min.y - grounded_box.min.y;
                let stepped = step_from_ground - Vector3::new(0.0, distance_to_ground, 0.0);
                let on_ground = movement.y != stepped.y && movement.y < 0.0;
                self.vertical_collision
                    .store(movement.y != stepped.y, Ordering::SeqCst);
                self.on_ground.store(on_ground, Ordering::SeqCst);
                // Vanilla checks support after the step, the pre-step support is stale.
                let supporting = on_ground
                    .then(|| {
                        let area = Self::support_test_area(&bounding_box.shift(stepped))
                            .expand_towards(-stepped.x, 0.0, -stepped.z);
                        let (collisions, block_positions) =
                            self.world.load().get_block_collisions(area, caller);
                        Self::supporting_block_after(
                            &collisions,
                            &block_positions,
                            &bounding_box,
                            stepped,
                            self.pos.load(),
                        )
                    })
                    .flatten();
                self.supporting_block_pos.store(supporting);
                self.horizontal_collision.store(
                    movement.x != stepped.x || movement.z != stepped.z,
                    Ordering::SeqCst,
                );
                return stepped;
            }
        }

        movement_step
    }

    /// Only living entities step up, and a player-ridden mob steps at least one block.
    fn max_up_step(caller: &dyn EntityBase) -> f32 {
        if let Some(mob) = caller.get_mob()
            && let Some(step) = mob.mob_max_up_step()
        {
            return step;
        }
        let Some(living) = caller.get_living_entity() else {
            return 0.0;
        };
        let step_height =
            living.get_attribute_value(&pumpkin_data::attributes::Attributes::STEP_HEIGHT) as f32;
        if caller
            .get_controlling_passenger()
            .is_some_and(|passenger| passenger.get_player().is_some())
        {
            step_height.max(1.0)
        } else {
            step_height
        }
    }

    fn candidate_step_up_heights(
        bounding_box: &BoundingBox,
        colliders: &[BoundingBox],
        max_step_height: f32,
        step_height_to_skip: f32,
    ) -> Vec<f32> {
        let mut candidates: Vec<f32> = Vec::with_capacity(4);
        for collider in colliders {
            for coord in [collider.min.y, collider.max.y] {
                let relative_coord = (coord - bounding_box.min.y) as f32;
                if relative_coord < 0.0 || relative_coord == step_height_to_skip {
                    continue;
                }
                if relative_coord > max_step_height {
                    break;
                }
                if !candidates.contains(&relative_coord) {
                    candidates.push(relative_coord);
                }
            }
        }
        candidates.sort_by(f32::total_cmp);
        candidates
    }

    /// Resolves Y first, then the larger horizontal axis last.
    fn collide_with_boxes(
        movement: Vector3<f64>,
        bounding_box: BoundingBox,
        colliders: &[BoundingBox],
    ) -> Vector3<f64> {
        let axes = if movement.x.abs() < movement.z.abs() {
            [Axis::Y, Axis::Z, Axis::X]
        } else {
            [Axis::Y, Axis::X, Axis::Z]
        };
        let mut resolved = Vector3::new(0.0, 0.0, 0.0);
        for axis in axes {
            let mut amount = movement.get_axis(axis);
            if amount == 0.0 {
                continue;
            }
            let moved = bounding_box.shift(resolved);
            for collider in colliders {
                amount = Self::collide_axis(&moved, collider, axis, amount);
            }
            resolved.set_axis(axis, amount);
        }
        resolved
    }

    /// How far `moving` can travel along `axis` before it hits `other`.
    fn collide_axis(moving: &BoundingBox, other: &BoundingBox, axis: Axis, amount: f64) -> f64 {
        const EPSILON: f64 = 1.0E-7;
        let overlaps = [Axis::X, Axis::Y, Axis::Z]
            .into_iter()
            .filter(|&other_axis| other_axis != axis)
            .all(|other_axis| {
                moving.max.get_axis(other_axis) - EPSILON > other.min.get_axis(other_axis)
                    && moving.min.get_axis(other_axis) + EPSILON < other.max.get_axis(other_axis)
            });
        if !overlaps {
            return amount;
        }
        if amount > 0.0 && other.min.get_axis(axis) >= moving.max.get_axis(axis) - EPSILON {
            amount.min(other.min.get_axis(axis) - moving.max.get_axis(axis))
        } else if amount < 0.0 && other.max.get_axis(axis) <= moving.min.get_axis(axis) + EPSILON {
            amount.max(other.max.get_axis(axis) - moving.min.get_axis(axis))
        } else {
            amount
        }
    }

    /// Block shapes (including moving pistons) precede entities in collide_along.
    /// Once they stop the only moving axis at +0, any additional shape returns
    /// +0 immediately, and only block positions participate in support selection.
    fn collide_grounded_vertical(
        &self,
        movement: Vector3<f64>,
        caller: &dyn EntityBase,
        nearby: impl FnOnce() -> Vec<BoundingBox>,
    ) -> Vector3<f64> {
        self.vertical_collision.store(false, Ordering::SeqCst);
        if movement.length_squared() == 0.0 {
            return movement;
        }
        let bounds = self.bounding_box.load();
        let collision = with_scan_buffers(|shapes, positions| {
            self.world.load().get_block_collisions_into(
                bounds.stretch(movement),
                caller,
                shapes,
                positions,
            );
            let floor = self.collide_with_shapes(movement, &bounds, shapes, positions);
            if floor.movement.y.to_bits() == 0 {
                return floor;
            }
            let others = nearby();
            if others.is_empty() {
                return floor;
            }
            shapes.extend(others);
            self.collide_with_shapes(movement, &bounds, shapes, positions)
        });
        self.finish_collision(movement, collision)
    }

    fn collide_bounding_box(
        &self,
        movement: Vector3<f64>,
        caller: &dyn EntityBase,
        entity_colliders: &[BoundingBox],
    ) -> Vector3<f64> {
        self.vertical_collision.store(false, Ordering::SeqCst);
        if movement.length_squared() == 0.0 {
            return movement;
        }
        let collision = self.collide_with_entities(movement, caller, entity_colliders);
        self.finish_collision(movement, collision)
    }

    fn finish_collision(&self, movement: Vector3<f64>, collision: Collision) -> Vector3<f64> {
        // Vanilla `onGround`: stopped while moving down, even with no supporting block found.
        self.on_ground
            .store(collision.vertical && movement.y < 0.0, Ordering::SeqCst);
        self.supporting_block_pos.store(collision.supporting);
        self.horizontal_collision
            .store(collision.horizontal, Ordering::SeqCst);
        self.vertical_collision
            .store(collision.vertical, Ordering::SeqCst);
        collision.movement
    }

    pub(crate) fn get_entity_collisions(
        &self,
        test_area: &BoundingBox,
        caller: &dyn EntityBase,
    ) -> Vec<BoundingBox> {
        self.entity_colliders(test_area, caller, false)
    }

    fn entity_colliders(
        &self,
        test_area: &BoundingBox,
        caller: &dyn EntityBase,
        compact_mob: bool,
    ) -> Vec<BoundingBox> {
        #[cfg(test)]
        let _probe = crate::world::probe::span("mv.adj.entity_colliders");
        let mut collisions = Vec::new();
        let found = if compact_mob {
            // Player uses EntityBase's unconditional false is_collidable, so
            // omitting the player registry cannot change the obstacle order.
            let world = self.world.load();
            world.entity_index.mob_obstacles(&world.entities.load(), test_area)
        } else {
            self.world.load().get_all_at_box(test_area)
        };
        for entity in found {
            let other = entity.get_entity();
            if other.entity_id != self.entity_id
                && !entity.is_spectator()
                && entity.is_collidable(Some(caller))
                && !self.is_passenger_of_same_vehicle(other)
            {
                collisions.push(other.bounding_box.load());
            }
        }
        collisions
    }

    /// Where vanilla's `Entity.move(MoverType.PLAYER, delta)` takes a player when the server
    /// repeats a client move (`handlePlayerPositionChange`, `handleMoveVehicle`): the stuck speed
    /// multiplier (cobweb, berry bush, powder snow) is used up and zeroes the velocity, then the
    /// blocks and step-up stop it. The collision flags stay as they were: the client's move sets
    /// them afterwards.
    pub(crate) fn simulate_player_move(
        &self,
        caller: &dyn EntityBase,
        mut delta: Vector3<f64>,
    ) -> Vector3<f64> {
        let start = self.pos.load();
        if self.no_physics.load(Ordering::Relaxed) {
            return start + delta;
        }
        let multiplier = self.movement_multiplier.swap(Vector3::default());
        if multiplier.length_squared() > 1.0e-7 {
            delta = delta.multiply(multiplier.x, multiplier.y, multiplier.z);
            self.velocity.store(Vector3::default());
        }
        let delta = self.back_off_from_edge(caller, delta);
        let on_ground = self.on_ground.load(Ordering::SeqCst);
        let horizontal = self.horizontal_collision.load(Ordering::SeqCst);
        let vertical = self.vertical_collision.load(Ordering::SeqCst);
        let supporting = self.supporting_block_pos.load();
        let moved = self.adjust_movement_with_border(delta, caller, true, false);
        // `Entity.move`: a fast move through water or a block that resets falls (ladders,
        // cobwebs, ...) ends the fall.
        let moved_sq = moved.length_squared();
        if (moved_sq > 1.0e-7 || delta.length_squared() - moved_sq < 1.0e-7)
            && self.fall_distance.load() != 0.0
            && moved_sq >= 1.0
        {
            let check = moved.length().min(8.0);
            let to = start + moved.normalize() * check;
            let hit = self
                .world
                .load()
                .clip(&pumpkin_world::clip::ClipContext::new(
                    start,
                    to,
                    pumpkin_world::clip::ClipBlock::FallDamageResetting,
                    pumpkin_world::clip::ClipFluid::Water,
                ));
            if !hit.is_miss {
                self.fall_distance.store(0.0);
            }
        }
        self.on_ground.store(on_ground, Ordering::SeqCst);
        self.horizontal_collision
            .store(horizontal, Ordering::SeqCst);
        self.vertical_collision.store(vertical, Ordering::SeqCst);
        self.supporting_block_pos.store(supporting);
        start + moved
    }

    /// Vanilla `Player.maybeBackOffFromEdge` for a `MoverType.PLAYER` move: a sneaking player
    /// on the ground does not walk off an edge higher than its step height. Only for a player
    /// moving itself (a vehicle is not a player).
    fn back_off_from_edge(&self, caller: &dyn EntityBase, delta: Vector3<f64>) -> Vector3<f64> {
        const STEP: f64 = 0.05;
        let Some(player) = caller.get_player() else {
            return delta;
        };
        if !std::ptr::eq(player.get_entity(), self)
            || player
                .abilities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .flying
            || delta.y > 0.0
            || !self.sneaking.load(Ordering::Relaxed)
        {
            return delta;
        }
        let max_down_step = f64::from(Self::max_up_step(caller));
        // `isAboveGround`.
        let fall_distance = self.fall_distance.load();
        if !(self.on_ground.load(Ordering::SeqCst)
            || fall_distance < max_down_step
                && !self.can_fall_at_least(caller, 0.0, 0.0, max_down_step - fall_distance))
        {
            return delta;
        }
        // `Math.signum`, which is 0 for 0.
        let signum = |value: f64| if value == 0.0 { 0.0 } else { value.signum() };
        let (mut delta_x, mut delta_z) = (delta.x, delta.z);
        let step_x = signum(delta_x) * STEP;
        let step_z = signum(delta_z) * STEP;
        while delta_x != 0.0 && self.can_fall_at_least(caller, delta_x, 0.0, max_down_step) {
            if delta_x.abs() <= STEP {
                delta_x = 0.0;
                break;
            }
            delta_x -= step_x;
        }
        while delta_z != 0.0 && self.can_fall_at_least(caller, 0.0, delta_z, max_down_step) {
            if delta_z.abs() <= STEP {
                delta_z = 0.0;
                break;
            }
            delta_z -= step_z;
        }
        while delta_x != 0.0
            && delta_z != 0.0
            && self.can_fall_at_least(caller, delta_x, delta_z, max_down_step)
        {
            if delta_x.abs() <= STEP {
                delta_x = 0.0;
            } else {
                delta_x -= step_x;
            }
            if delta_z.abs() <= STEP {
                delta_z = 0.0;
            } else {
                delta_z -= step_z;
            }
        }
        Vector3::new(delta_x, delta.y, delta_z)
    }

    /// Vanilla `Player.canFallAtLeast`: nothing below the box shifted by `delta_x`, `delta_z`
    /// for `min_height` (`Level.noCollision`: blocks, hard-colliding entities, the border).
    fn can_fall_at_least(
        &self,
        caller: &dyn EntityBase,
        delta_x: f64,
        delta_z: f64,
        min_height: f64,
    ) -> bool {
        let bounding_box = self.bounding_box.load();
        let area = BoundingBox::new(
            Vector3::new(
                bounding_box.min.x + 1.0e-7 + delta_x,
                bounding_box.min.y - min_height - 1.0e-7,
                bounding_box.min.z + 1.0e-7 + delta_z,
            ),
            Vector3::new(
                bounding_box.max.x - 1.0e-7 + delta_x,
                bounding_box.min.y,
                bounding_box.max.z - 1.0e-7 + delta_z,
            ),
        );
        let world = self.world.load();
        if !world.no_block_collision_for(caller, area)
            || !self.get_entity_collisions(&area, caller).is_empty()
        {
            return false;
        }
        !world
            .worldborder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .collides_at(self.pos.load(), &area)
    }

    /// The collision shapes `hasNewCollision` looks at: the boxes of every block and of every
    /// hard-colliding entity around `area`, one entry per block or entity.
    pub(crate) fn collision_shapes(
        &self,
        area: &BoundingBox,
        caller: &dyn EntityBase,
        bottom: f64,
    ) -> Vec<Vec<BoundingBox>> {
        let world = self.world.load();
        let (boxes, positions) = world.get_block_collisions(*area, caller);
        let mut shapes = Vec::with_capacity(positions.len());
        let mut start = 0;
        for &(end, pos) in &positions {
            // Moonrise keeps the whole shape of a block the new box touches, so a stair the old
            // box is already in is not new where the new box only reaches its other part.
            let state = world.get_block_state(&pos);
            let block = pumpkin_data::Block::from_state_id(state.id);
            if block == &pumpkin_data::Block::SCAFFOLDING {
                // Added below, with the entity at its new position.
                start = end;
                continue;
            }
            let whole: Vec<BoundingBox> = if block == &pumpkin_data::Block::POWDER_SNOW
                || block == &pumpkin_data::Block::WATER
                || block == &pumpkin_data::Block::LAVA
            {
                Vec::new()
            } else {
                state
                    .get_block_collision_shapes_at(&pos)
                    .map(|part| part.at_pos(pos))
                    .collect()
            };
            if whole.is_empty() {
                shapes.push(boxes[start..end].to_vec());
            } else {
                shapes.push(whole);
            }
            start = end;
        }
        if start < boxes.len() {
            shapes.extend(boxes[start..].iter().map(|part| vec![*part]));
        }
        // Scaffolding as it is for the entity standing at `bottom` (Paper has moved it there).
        let descending = self.is_sneaking();
        let min = BlockPos::floored_v(area.min.add_raw(-1.0e-7, -1.0e-7, -1.0e-7));
        let max = BlockPos::floored_v(area.max.add_raw(1.0e-7, 1.0e-7, 1.0e-7));
        for pos in BlockPos::iterate(min, max) {
            let state = world.get_block_state(&pos);
            if pumpkin_data::Block::from_state_id(state.id) != &pumpkin_data::Block::SCAFFOLDING {
                continue;
            }
            let whole: Vec<BoundingBox> = crate::block::blocks::scaffolding::collision_shapes_for(
                state.id, &pos, bottom, descending,
            )
            .into_iter()
            .map(|part| part.at_pos(pos))
            .collect();
            if !whole.is_empty() {
                shapes.push(whole);
            }
        }
        shapes.extend(
            self.get_entity_collisions(area, caller)
                .into_iter()
                .map(|other| vec![other]),
        );
        shapes
    }

    /// Vanilla `collide` without writing state.
    pub(crate) fn collide(&self, movement: Vector3<f64>, caller: &dyn EntityBase) -> Collision {
        let test_area = self
            .bounding_box
            .load()
            .stretch(movement)
            .expand_all(1.0e-7);
        #[cfg(test)]
        let probe = crate::world::probe::span("mv.collide.entities");
        let entity_colliders = self.get_entity_collisions(&test_area, caller);
        #[cfg(test)]
        drop(probe);
        #[cfg(test)]
        let _probe = crate::world::probe::span("mv.collide.blocks");
        self.collide_with_entities(movement, caller, &entity_colliders)
    }

    pub(crate) fn collide_with_entities(
        &self,
        movement: Vector3<f64>,
        caller: &dyn EntityBase,
        entity_colliders: &[BoundingBox],
    ) -> Collision {
        let bounding_box = self.bounding_box.load();
        with_scan_buffers(|collisions, block_positions| {
            self.world.load().get_block_collisions_into(
                bounding_box.stretch(movement),
                caller,
                collisions,
                block_positions,
            );
            collisions.extend(entity_colliders.iter().copied());
            self.collide_with_shapes(movement, &bounding_box, collisions, block_positions)
        })
    }

    /// The rest of [`Self::collide_with_entities`] once the shapes are known.
    #[expect(clippy::float_cmp)]
    fn collide_with_shapes(
        &self,
        movement: Vector3<f64>,
        bounding_box: &BoundingBox,
        collisions: &[BoundingBox],
        block_positions: &[(usize, BlockPos)],
    ) -> Collision {
        if collisions.is_empty() {
            return Collision::free(movement);
        }

        // Vanilla `collideWithShapes`: Y, then the larger horizontal axis, on the already moved box.
        let order = if movement.x.abs() < movement.z.abs() {
            [Axis::Y, Axis::Z, Axis::X]
        } else {
            [Axis::Y, Axis::X, Axis::Z]
        };
        let mut adjusted_movement = Vector3::new(0.0, 0.0, 0.0);
        for axis in order {
            let wanted = movement.get_axis(axis);
            if wanted == 0.0 {
                continue;
            }
            let (allowed, _) = bounding_box
                .shift(adjusted_movement)
                .collide_along(axis, collisions, wanted);
            adjusted_movement.set_axis(axis, allowed);
        }

        // Vanilla `Mth.equal`: sideways cuts under 1e-5 are not a collision.
        let horizontal = (movement.x - adjusted_movement.x).abs() >= 1.0e-5
            || (movement.z - adjusted_movement.z).abs() >= 1.0e-5;
        let vertical = adjusted_movement.y != movement.y;

        let supporting = if vertical && movement.y < 0.0 {
            Self::supporting_block_after(
                collisions,
                block_positions,
                bounding_box,
                adjusted_movement,
                self.pos.load(),
            )
        } else {
            None
        };

        Collision {
            movement: adjusted_movement,
            supporting,
            horizontal,
            vertical,
        }
    }

    /// Vanilla `checkSupportingBlock`: a thin box under the final position, else under the start X/Z.
    fn supporting_block_after(
        collisions: &[BoundingBox],
        block_positions: &[(usize, BlockPos)],
        start_box: &BoundingBox,
        movement: Vector3<f64>,
        start_pos: Vector3<f64>,
    ) -> Option<BlockPos> {
        let test_area = Self::support_test_area(&start_box.shift(movement));
        let position = start_pos + movement;
        Self::find_supporting_block(collisions, block_positions, &test_area, &position).or_else(
            || {
                Self::find_supporting_block(
                    collisions,
                    block_positions,
                    &test_area.shift(Vector3::new(-movement.x, 0.0, -movement.z)),
                    &position,
                )
            },
        )
    }

    fn support_test_area(final_box: &BoundingBox) -> BoundingBox {
        BoundingBox::new(
            Vector3::new(final_box.min.x, final_box.min.y - 1.0e-6, final_box.min.z),
            Vector3::new(final_box.max.x, final_box.min.y, final_box.max.z),
        )
    }

    /// Vanilla `CollisionGetter.findSupportingBlock`: the colliding block closest to `position`.
    fn find_supporting_block(
        collisions: &[BoundingBox],
        block_positions: &[(usize, BlockPos)],
        area: &BoundingBox,
        position: &Vector3<f64>,
    ) -> Option<BlockPos> {
        let mut best: Option<(f64, BlockPos)> = None;
        let mut start = 0;
        for &(end, pos) in block_positions {
            if collisions[start..end].iter().any(|s| s.intersects(area)) {
                let distance = pos.to_centered_f64().squared_distance_to_vec(position);
                // Ties go to the larger position in vanilla `Vec3i.compareTo` order (y, z, x).
                let better = best.is_none_or(|(best_distance, best_pos)| {
                    distance < best_distance
                        || (distance == best_distance
                            && (best_pos.0.y, best_pos.0.z, best_pos.0.x)
                                < (pos.0.y, pos.0.z, pos.0.x))
                });
                if better {
                    best = Some((distance, pos));
                }
            }
            start = end;
        }
        best.map(|(_, pos)| pos)
    }

    /// Applies knockback to the entity, following vanilla Minecraft's mechanics.
    /// `LivingEntity.takeKnockback()`
    /// This function calculates the entity's new velocity based on the specified knockback strength and direction.
    ///
    /// Knockback resistance is not applied here, because it is a `LivingEntity`
    /// attribute and this is an `Entity` method. Callers modelling vanilla's
    /// `LivingEntity.knockback` scale `strength` with
    /// `combat::knockback_after_resistance` first; callers modelling vanilla's raw
    /// `Entity.push` (such as the ender dragon) pass `strength` unscaled.
    pub fn apply_knockback(
        &self,
        strength: f64,
        mut x: f64,
        mut z: f64,
        attacker: Option<&Self>,
        cause: &'static str,
    ) {
        if strength <= 0.0 {
            // No vanilla knockback, but plugins can still add one
            if let Some(knockback) =
                self.fire_knockback_events(strength, Vector3::default(), attacker, attacker, cause)
                && knockback != Vector3::default()
            {
                self.velocity_dirty.store(true, Ordering::SeqCst);
                self.velocity.store(self.velocity.load() + knockback);
            }
            return;
        }

        // This has some vanilla magic

        while x.mul_add(x, z * z) < 1.0E-5 {
            x = (rand::random::<f64>() - rand::random::<f64>()) * 0.01;

            z = (rand::random::<f64>() - rand::random::<f64>()) * 0.01;
        }

        let var8 = Vector3::new(x, 0.0, z).normalize() * strength;

        let velocity = self.velocity.load();
        let target = Vector3::new(
            velocity.x / 2.0 - var8.x,
            if self.on_ground.load(Relaxed) {
                (velocity.y / 2.0 + strength).min(0.4)
            } else {
                velocity.y
            },
            velocity.z / 2.0 - var8.z,
        );
        let Some(knockback) =
            self.fire_knockback_events(strength, target - velocity, attacker, attacker, cause)
        else {
            return;
        };
        self.velocity_dirty.store(true, Ordering::SeqCst);
        self.velocity.store(velocity + knockback);
    }

    /// Fires `EntityKnockbackEvent`, then `EntityKnockbackByEntityEvent` with an attacker
    /// -> `None` if cancelled, else the velocity change. `cause` is a name of Paper's
    /// `EntityKnockbackEvent.Cause`.
    pub fn fire_knockback_events(
        &self,
        strength: f64,
        knockback: Vector3<f64>,
        hit_by: Option<&Self>,
        attacker: Option<&Self>,
        cause: &'static str,
    ) -> Option<Vector3<f64>> {
        let Some(server) = self.world.load().server.upgrade() else {
            return Some(knockback);
        };
        let mut event =
            crate::plugin::api::events::entity::entity_knockback::EntityKnockbackEvent {
                entity_id: self.entity_id,
                hit_by_id: hit_by.map(|entity| entity.entity_id),
                attacker_id: attacker.map(|attacker| attacker.entity_id),
                cause,
                strength,
                knockback,
                cancelled: false,
            };
        event = server.plugin_manager.fire_blocking(&server, event);
        let mut knockback = event.knockback;
        let mut cancelled = event.cancelled;
        if let Some(attacker) = attacker {
            let mut event = crate::plugin::api::events::entity::entity_knockback_by_entity::EntityKnockbackByEntityEvent::new(
                self.entity_id,
                attacker.entity_id,
                strength,
                knockback.x,
                knockback.y,
                knockback.z,
            );
            event.cancelled = cancelled;
            event = server.plugin_manager.fire_blocking(&server, event);
            knockback = Vector3::new(event.x, event.y, event.z);
            cancelled = event.cancelled;
        }
        (!cancelled).then_some(knockback)
    }

    // Part of LivingEntity.tickMovement() in yarn

    pub fn check_zero_velo(&self) {
        let mut motion = self.velocity.load();

        if self.entity_type == &EntityType::PLAYER {
            if motion.horizontal_length_squared() < 9.0E-6 {
                motion.x = 0.0;

                motion.z = 0.0;
            }
        } else {
            if motion.x.abs() < 0.003 {
                motion.x = 0.0;
            }

            if motion.z.abs() < 0.003 {
                motion.z = 0.0;
            }
        }

        if motion.y.abs() < 0.003 {
            motion.y = 0.0;
        }

        self.velocity.store(motion);
    }

    #[expect(dead_code)]
    const fn tick_block_underneath() {
        // let world = self.world.read();

        // let (pos, block, state) = self.get_block_with_y_offset(0.2);

        // world
        //     .block_registry
        //     .on_stepped_on(&world, caller, pos, block, state)
        //     ;

        // TODO: Add this to on_stepped_on

        /*


        if self.on_ground.load(Ordering::SeqCst) {


            let (_pos, block, state) = self.get_block_with_y_offset(0.2);


            if let Some(live) = living {


                if block == Block::CAMPFIRE


                    || block == Block::SOUL_CAMPFIRE


                        && CampfireLikeProperties::from_state_id(state.id).r#signal_fire


                {


                    let _ = live.damage(1.0, DamageType::CAMPFIRE);


                }





                if block == Block::MAGMA_BLOCK {


                    let _ = live.damage(1.0, DamageType::HOT_FLOOR);


                }


            }


        }


        */
    }

    // TODO: vanilla `applyEffectsFromBlocks` checks the blocks along every move of the tick,
    // not only the final box.
    pub fn tick_block_collisions(&self, caller: &dyn EntityBase) -> bool {
        if !self.is_affected_by_blocks() {
            return false;
        }

        let bounding_box = self.bounding_box.load();
        let aabb = bounding_box.expand(-1.0e-7, -1.0e-7, -1.0e-7);

        let min = aabb.min_block_pos();
        let max = aabb.max_block_pos();

        let eye_height = self.get_eye_height();
        let eye_width = f64::from(self.width()) * 0.8;
        let mut eye_level_box = aabb;
        let shrink_x = (aabb.max.x - aabb.min.x - eye_width) / 2.0;
        let shrink_z = (aabb.max.z - aabb.min.z - eye_width) / 2.0;
        eye_level_box.min.x += shrink_x;
        eye_level_box.max.x -= shrink_x;
        eye_level_box.min.z += shrink_z;
        eye_level_box.max.z -= shrink_z;
        eye_level_box.min.y += eye_height;
        eye_level_box.max.y = eye_level_box.min.y;

        let mut suffocating = false;
        let world = self.world.load();
        // Read once for the box until a block reacts to the entity (it may change blocks).
        let mut blocks = crate::world::block_box::BoxReader::new(&world, min, max);

        for pos in BlockPos::iterate(min, max) {
            let (block, state) = BlockState::from_id_with_block(blocks.state_id(&pos));
            if state.is_air() {
                continue;
            }

            let check_suffocation = !suffocating && state.is_suffocating();

            World::check_collision(
                &bounding_box,
                pos,
                state,
                check_suffocation,
                |collision_shape: &BoundingBox| {
                    if collision_shape.intersects(&eye_level_box) {
                        suffocating = true;
                    }
                },
            );

            let collision_shape = if block == &Block::POWDER_SNOW {
                crate::block::blocks::powder_snow::inside_collision_shape_for_entity(caller, &pos)
            } else {
                world
                    .block_registry
                    .get_inside_collision_shape(block, &world, state, &pos)
            };

            if bounding_box.intersects(&collision_shape.at_pos(pos)) {
                if block == &Block::POWDER_SNOW {
                    self.is_in_powder_snow.store(true, Relaxed);
                }
                if let Some(server_arc) = world.server.upgrade() {
                    blocks.invalidate();
                    world.block_registry.on_entity_collision(
                        block,
                        &world,
                        caller,
                        &pos,
                        state,
                        &server_arc,
                    );
                }
            }
        }

        suffocating
    }

    /// vpsand: vanilla `checkInsideBlocks` along this tick's own move, `from` to the position
    /// now, for an entity whose move is its only movement of the tick (falling blocks): the move
    /// is split by axis (Y first, then X and Z by `Direction.axisStepOrder`), a block counts when
    /// its inside shape meets the box swept along a part, in the order of travel, and each block
    /// only once per tick. So a fast falling block cannot pass through a thin inside shape (the
    /// end portal's y 0.375..0.75) unseen. The other entities still check their final box
    /// ([`Self::tick_block_collisions`]).
    pub fn tick_block_collisions_swept(&self, caller: &dyn EntityBase, from: Vector3<f64>) {
        if !self.is_affected_by_blocks() {
            return;
        }
        let to = self.pos.load();
        let end_box = self.bounding_box.load();
        let box_at = |at: Vector3<f64>| {
            if at == to {
                end_box
            } else {
                end_box.shift(at - to)
            }
        };
        let delta = to - from;
        let axes: [u8; 3] = if delta.x.abs() < delta.z.abs() {
            [1, 2, 0]
        } else {
            [1, 0, 2]
        };
        let mut parts = Vec::with_capacity(3);
        let mut at = from;
        for axis in axes {
            let mut next = at;
            match axis {
                0 => next.x = at.x + delta.x,
                1 => next.y = at.y + delta.y,
                _ => next.z = at.z + delta.z,
            }
            if next != at {
                parts.push((at, next));
                at = next;
            }
        }
        if parts.is_empty() {
            parts.push((to, to));
        } else if let Some(last) = parts.last_mut() {
            last.1 = to;
        }
        let world = self.world.load();
        let Some(server) = world.server.upgrade() else {
            return;
        };
        let mut visited = HashSet::new();
        for (start, end) in parts {
            let (a, b) = (box_at(start), box_at(end));
            let swept = BoundingBox::new(
                Vector3::new(
                    a.min.x.min(b.min.x),
                    a.min.y.min(b.min.y),
                    a.min.z.min(b.min.z),
                ),
                Vector3::new(
                    a.max.x.max(b.max.x),
                    a.max.y.max(b.max.y),
                    a.max.z.max(b.max.z),
                ),
            );
            let cells = swept.expand(-1.0e-7, -1.0e-7, -1.0e-7);
            let travel = end - start;
            let mut blocks: Vec<BlockPos> =
                BlockPos::iterate(cells.min_block_pos(), cells.max_block_pos()).collect();
            // In the order of travel (vanilla `betweenCornersInDirection` and the walk along it).
            let sign = |v: f64| if v < 0.0 { -1 } else { 1 };
            let (sx, sy, sz) = (sign(travel.x), sign(travel.y), sign(travel.z));
            blocks.sort_by_key(|pos| (pos.0.y * sy, pos.0.x * sx, pos.0.z * sz));
            for pos in blocks {
                if !self.is_alive() {
                    return;
                }
                let (block, state) = world.get_block_and_state(&pos);
                if state.is_air() {
                    continue;
                }
                let shape = if block == &Block::POWDER_SNOW {
                    crate::block::blocks::powder_snow::inside_collision_shape_for_entity(
                        caller, &pos,
                    )
                } else {
                    world
                        .block_registry
                        .get_inside_collision_shape(block, &world, state, &pos)
                };
                if swept.intersects(&shape.at_pos(pos)) && visited.insert(pos) {
                    if block == &Block::POWDER_SNOW {
                        self.is_in_powder_snow.store(true, Relaxed);
                    }
                    world
                        .block_registry
                        .on_entity_collision(block, &world, caller, &pos, state, &server);
                }
            }
        }
    }

    pub fn update_last_pos(&self) -> Vector3<f64> {
        let pos = self.pos.load();
        let old = self.last_pos.load();
        // A player's movement is its last client move, set by the move handlers
        if self.entity_type != &EntityType::PLAYER {
            self.movement.store(pos - old);
        }
        self.last_pos.store(pos);
        old
    }

    /// Vanilla `Entity.push(Vec3)`. A player's pushes are also kept apart for Bedrock,
    /// whose client doesn't predict them.
    pub fn push_by(&self, impulse: Vector3<f64>) {
        self.velocity.store(self.velocity.load() + impulse);
        self.velocity_dirty.store(true, Ordering::SeqCst);
        if self.entity_type == &EntityType::PLAYER {
            self.push_impulse.store(self.push_impulse.load() + impulse);
        }
    }

    /// `push_by` on the pusher in its own `pushEntities`, which stays off the Bedrock impulse.
    pub fn push_back_by(&self, impulse: Vector3<f64>) {
        self.velocity.store(self.velocity.load() + impulse);
        self.velocity_dirty.store(true, Ordering::SeqCst);
    }

    /// [`EntityBase::known_movement`] for callers holding only the base entity.
    pub fn known_movement(&self) -> Vector3<f64> {
        self.world
            .load()
            .get_entity_by_id(self.entity_id)
            .map_or_else(|| self.velocity.load(), |entity| entity.known_movement())
    }

    // updateWaterState() in yarn

    fn update_fluid_state(&self, caller: &dyn EntityBase) {
        let world = self.world.load();
        for (fluid, pos) in self.update_fluid_interaction(caller) {
            world
                .block_registry
                .on_entity_collision_fluid(fluid, &pos, caller);
        }
    }

    /// Vanilla `Entity.updateFluidInteraction`: fluid flags and current push only, without the
    /// fluid's `entityInside` effects. Returns the fluids the entity is in and where.
    fn update_fluid_interaction(&self, caller: &dyn EntityBase) -> Vec<(&'static Fluid, BlockPos)> {
        #[cfg(test)]
        let _probe = crate::world::probe::span("mv.fluid");
        let is_pushed = caller.is_pushed_by_fluids();
        let mut fluids = BTreeMap::new();

        let water_push = Vector3::default();

        let water_n = 0;

        let lava_push = Vector3::default();

        let lava_n = 0;

        let mut fluid_push = [water_push, lava_push];

        let mut fluid_n = [water_n, lava_n];

        let mut in_fluid = [false, false];

        // The maximum fluid height found

        let mut fluid_height: [f64; 2] = [0.0, 0.0];

        let entity_box = self.bounding_box.load();
        let bounding_box = entity_box.expand(-0.001, -0.001, -0.001);

        let min = bounding_box.min_block_pos();

        let max = bounding_box.max_block_pos();

        let world = self.world.load();
        // Only reads blocks: one read of the box holds for the whole scan.
        let blocks = crate::world::block_box::BoxReader::new(&world, min, max);

        for x in min.0.x..=max.0.x {
            for y in min.0.y..=max.0.y {
                for z in min.0.z..=max.0.z {
                    let pos = BlockPos::new(x, y, z);

                    let (fluid, state) = Fluid::fluid_state_of(blocks.state_id(&pos));

                    if fluid.id != Fluid::EMPTY.id {
                        let surface_y =
                            f64::from(world.get_fluid_height(&pos, fluid, &state)) + f64::from(y);

                        if surface_y >= bounding_box.min.y {
                            let marginal_height = surface_y - entity_box.min.y;
                            let i = usize::from(fluid.matches_type(&Fluid::LAVA));

                            fluid_height[i] = fluid_height[i].max(marginal_height);

                            in_fluid[i] = true;

                            if !is_pushed {
                                fluids.insert(fluid.to_flowing().id, (fluid.to_flowing(), pos));

                                continue;
                            }

                            let mut fluid_velo = world.get_fluid_velocity(pos, fluid, &state);

                            if fluid_height[i] < 0.4 {
                                fluid_velo = fluid_velo * fluid_height[i];
                            }

                            fluid_push[i] += fluid_velo;

                            fluid_n[i] += 1;

                            fluids.insert(fluid.to_flowing().id, (fluid.to_flowing(), pos));
                        }
                    }
                }
            }
        }

        let lava_speed = lava_push_speed(world.dimension.fast_lava);

        self.push_by_fluid(WATER_PUSH_SPEED, fluid_push[0], fluid_n[0]);

        self.push_by_fluid(lava_speed, fluid_push[1], fluid_n[1]);

        let water_height = fluid_height[0];

        let in_water = in_fluid[0];

        if in_water {
            self.fall_distance.store(0.0);

            if !self.touching_water.load(Ordering::SeqCst)
                && !self.first_tick.load(Ordering::Relaxed)
            {
                caller.do_water_splash_effect(caller);
            }
        }

        self.water_height.store(water_height);

        self.touching_water.store(in_water, Ordering::SeqCst);

        let lava_height = fluid_height[1];

        let in_lava = in_fluid[1];

        // Vanilla halves it once per tick through `isInLava`, which skips the first tick.
        if in_lava && !self.first_tick.load(Ordering::Relaxed) {
            self.fall_distance.store(self.fall_distance.load() / 2.0);
        }

        self.lava_height.store(lava_height);

        self.touching_lava.store(in_lava, Ordering::SeqCst);

        // BTreeMap auto-sorts water before lava as in vanilla
        fluids.into_values().collect()
    }

    fn push_by_fluid(&self, speed: f64, mut push: Vector3<f64>, n: usize) {
        if push.length_squared() != 0.0 {
            if n > 0 {
                push = push * (1.0 / (n as f64));
            }

            if self.entity_type != &EntityType::PLAYER {
                push = push.normalize();
            }

            push = push * speed;

            let velo = self.velocity.load();

            if velo.x.abs() < 0.003 && velo.z.abs() < 0.003 && velo.length_squared() < 0.000_020_25
            {
                push = push.normalize() * 0.0045;
            }

            self.velocity.store(velo + push);
        }
    }

    fn get_pos_with_y_offset(
        &self,
        offset: f64,
    ) -> (
        BlockPos,
        Option<&'static Block>,
        Option<&'static BlockState>,
    ) {
        if let Some(mut supporting_block) = self.supporting_block_pos.load() {
            if offset > 1.0e-5 {
                let (block, state) = self.world.load().get_block_and_state(&supporting_block);

                // if let Some(props) = block.properties(state.id) {
                //     let name = props.;

                //     if offset <= 0.5
                //         && (name == "OakFenceLikeProperties"
                //             || name == "ResinBrickWallLikeProperties"
                //             || name == "OakFenceGateLikeProperties"
                //                 && OakFenceGateLikeProperties::from_state_id(state.id)
                //                     .r#open)
                //     {
                //         return (supporting_block, Some(block), Some(state));
                //     }
                // }

                supporting_block.0.y = (self.pos.load().y - offset).floor() as i32;

                return (supporting_block, Some(block), Some(state));
            }

            return (supporting_block, None, None);
        }

        let mut block_pos = self.block_pos.load();

        block_pos.0.y = (self.pos.load().y - offset).floor() as i32;

        (block_pos, None, None)
    }

    fn get_block_with_y_offset(
        &self,
        offset: f64,
    ) -> (BlockPos, &'static Block, &'static BlockState) {
        let (pos, block, state) = self.get_pos_with_y_offset(offset);

        if let (Some(b), Some(s)) = (block, state) {
            (pos, b, s)
        } else {
            let (b, s) = self.world.load().get_block_and_state(&pos);

            (pos, b, s)
        }
    }

    // Entity.updateVelocity in yarn

    fn update_velocity_from_input(&self, movement_input: Vector3<f64>, speed: f64) {
        let final_input = self.movement_input_to_velocity(movement_input, speed);

        self.velocity.store(self.velocity.load() + final_input);
    }

    // Entity.movementInputToVelocity in yarn

    fn movement_input_to_velocity(&self, movement_input: Vector3<f64>, speed: f64) -> Vector3<f64> {
        let yaw = f64::from(self.yaw.load()).to_radians();

        let dist = movement_input.length_squared();

        if dist < 1.0e-7 {
            return Vector3::default();
        }

        let input = if dist > 1.0 {
            movement_input.normalize() * speed
        } else {
            movement_input * speed
        };

        let sin = yaw.sin();

        let cos = yaw.cos();

        Vector3::new(
            input.x.mul_add(cos, -(input.z * sin)),
            input.y,
            input.z.mul_add(cos, input.x * sin),
        )
    }

    #[must_use]
    pub fn get_on_pos(&self) -> BlockPos {
        self.get_pos_with_y_offset(1.0e-5).0
    }

    #[must_use]
    pub fn get_block_pos_below_that_affects_my_movement(&self) -> BlockPos {
        self.get_pos_with_y_offset(0.500_001).0
    }

    #[must_use]
    pub fn get_block_speed_factor(&self) -> f32 {
        self.block_speed_factor(false)
    }

    #[expect(clippy::float_cmp)]
    fn block_speed_factor(&self, compact_mob: bool) -> f32 {
        let world = self.world.load();
        let here = self.block_pos.load();
        let (block, _state) = world.get_block_and_state(&here);
        let speed_factor_here = block.get_speed_factor();
        if block != &Block::WATER && block != &Block::BUBBLE_COLUMN {
            if speed_factor_here == 1.0 {
                let below_pos = if compact_mob {
                    // get_pos_with_y_offset also fetches the support's state;
                    // this caller only needs its X/Z and the adjusted Y.
                    let mut pos = self.supporting_block_pos.load().unwrap_or(here);
                    pos.0.y = (self.pos.load().y - 0.500_001).floor() as i32;
                    if pos == here {
                        return speed_factor_here;
                    }
                    pos
                } else {
                    self.get_block_pos_below_that_affects_my_movement()
                };
                let (below_block, _below_state) = world.get_block_and_state(&below_pos);
                below_block.get_speed_factor()
            } else {
                speed_factor_here
            }
        } else {
            speed_factor_here
        }
    }

    #[expect(clippy::float_cmp)]
    fn get_jump_velocity_multiplier(&self) -> f32 {
        let f = self
            .world
            .load()
            .get_block(&self.block_pos.load())
            .jump_velocity_multiplier;

        let g = self
            .get_block_with_y_offset(0.500_001)
            .1
            .jump_velocity_multiplier;

        if f == 1f32 { g } else { f }
    }

    pub fn move_pos(&self, delta: Vector3<f64>) {
        self.set_pos(self.pos.load() + delta);
    }

    // Move by a delta, adjust for collisions, and send

    /// What Bukkit calls a vehicle: everything that can be steered.
    fn is_bukkit_vehicle(&self) -> bool {
        self.entity_type.has_tag(&tag::EntityType::MINECRAFT_BOAT)
            || self.entity_type.resource_name.ends_with("minecart")
            || [
                &EntityType::HORSE,
                &EntityType::DONKEY,
                &EntityType::MULE,
                &EntityType::LLAMA,
                &EntityType::TRADER_LLAMA,
                &EntityType::CAMEL,
                &EntityType::CAMEL_HUSK,
                &EntityType::SKELETON_HORSE,
                &EntityType::ZOMBIE_HORSE,
                &EntityType::PIG,
                &EntityType::STRIDER,
                &EntityType::HAPPY_GHAST,
                &EntityType::NAUTILUS,
                &EntityType::ZOMBIE_NAUTILUS,
            ]
            .contains(&self.entity_type)
    }

    /// Fires `VehicleBlockCollisionEvent` for a vehicle that a block stopped.
    fn vehicle_hit_block(&self, motion: Vector3<f64>, moved: Vector3<f64>) {
        use crate::plugin::api::events::vehicle::vehicle_block_collision::VehicleBlockCollisionEvent;
        let world = self.world.load();
        if !world.has_plugin_handlers::<VehicleBlockCollisionEvent>() || !self.is_bukkit_vehicle() {
            return;
        }
        let (x, z) = match (motion.x - moved.x, motion.z - moved.z) {
            (x, _) if x != 0.0 => (x.signum() as i32, 0),
            (_, z) if z != 0.0 => (0, z.signum() as i32),
            // Nothing was in the way of what it tried this tick.
            _ => return,
        };
        let block_pos = BlockPos::floored_v(self.pos.load()).offset(Vector3::new(x, 0, z));
        if !world.get_block_state(&block_pos).is_air() {
            world.plugin_event(|| VehicleBlockCollisionEvent {
                vehicle_id: self.entity_id,
                block_pos,
                velocity: motion,
                cancelled: false,
            });
        }
    }

    // Does not send movement. That must be done separately
    pub fn move_entity(&self, caller: &dyn EntityBase, motion: Vector3<f64>) {
        self.move_with_collisions(caller, motion, None);
    }

    /// Only the built-in villager's own air travel opts in, never a piston,
    /// vehicle or externally requested movement of the very same entity.
    fn move_with_collisions(
        &self,
        caller: &dyn EntityBase,
        mut motion: Vector3<f64>,
        compact: Option<&LivingEntity>,
    ) {
        if caller.get_player().is_some() {
            return;
        }

        if self.no_physics.load(Ordering::Relaxed) {
            self.move_pos(motion);
            self.horizontal_collision.store(false, Ordering::Relaxed);
            self.vertical_collision.store(false, Ordering::Relaxed);
            self.on_ground.store(false, Ordering::Relaxed);

            return;
        }

        let movement_multiplier = self.movement_multiplier.swap(Vector3::default());

        if movement_multiplier.length_squared() > 1.0e-7 {
            motion = motion.multiply(
                movement_multiplier.x,
                movement_multiplier.y,
                movement_multiplier.z,
            );

            self.velocity.store(Vector3::default());
        }

        #[cfg(test)]
        let probe = crate::world::probe::span("mv.move.adjust");
        let final_move = self.adjust_movement_with_border(motion, caller, false, compact.is_some());
        #[cfg(test)]
        drop(probe);
        #[cfg(test)]
        let _probe = crate::world::probe::span("mv.move.post");

        self.move_pos(final_move);

        // Vanilla `Entity.move`: velocity is kept, a wall zeroes its axis, the speed factor only slows X/Z.
        let speed_factor = f64::from(compact.map_or_else(
            || caller.get_block_speed_factor(),
            |living| living.block_speed_factor(true),
        ));
        let mut velocity = self.velocity.load();
        if (motion.x - final_move.x).abs() >= 1.0e-5 {
            velocity.x = 0.0;
        }
        if (motion.z - final_move.z).abs() >= 1.0e-5 {
            velocity.z = 0.0;
        }
        self.velocity
            .store(velocity.multiply(speed_factor, 1.0, speed_factor));

        caller.check_fall_damage(caller, final_move.y, self.on_ground.load(Ordering::SeqCst));
        if self.horizontal_collision.load(Ordering::Relaxed) {
            self.vehicle_hit_block(motion, final_move);
        }

        let (effect_pos, effect_block, effect_state) = self.get_block_with_y_offset(0.2);
        if motion.y != final_move.y {
            if motion.y < 0.0 {
                let world = self.world.load();
                world
                    .block_registry
                    .update_entity_movement_after_fall_on(effect_block, caller);
            } else {
                // Vanilla `restituteMovementAfterCollisions`: block bounciness only applies when landing.
                // TODO vanilla also applies the `BOUNCINESS` attribute (+ sulfur cubes) on
                // walls and ceilings
                stop_vertical_movement_after_fall(caller);
            }
        }

        if self.is_removed() {
            return;
        }
        if compact.is_some() && final_move == Vector3::default() {
            // No displacement and no step due. Villagers never flap. Both
            // distance additions would add +0; keep the old path for -0/NaN.
            let walk = self.move_dist.load();
            let fly = self.fly_dist.load();
            if walk <= self.next_step.load()
                && walk.is_finite() && !walk.is_sign_negative()
                && fly.is_finite() && !fly.is_sign_negative()
            {
                return;
            }
        }
        self.emit_movement(caller, final_move, &effect_pos, effect_state);
    }

    /// Vanilla `Entity.move` with `MoverType.PISTON`.
    pub fn move_by_piston(&self, caller: &dyn EntityBase, motion: Vector3<f64>) {
        if self.no_physics.load(Ordering::Relaxed) {
            self.move_entity(caller, motion);
            return;
        }
        let motion = self.limit_piston_movement(motion);
        if motion == Vector3::default() {
            return;
        }
        if self
            .movement_multiplier
            .swap(Vector3::default())
            .length_squared()
            > 1.0e-7
        {
            self.velocity.store(Vector3::default());
        }
        caller.move_entity(caller, motion);
    }

    /// Vanilla `limitPistonMovement`: all pistons together move an entity at most half a block
    /// per axis and tick.
    fn limit_piston_movement(&self, motion: Vector3<f64>) -> Vector3<f64> {
        const TICK_MOVEMENT: f64 = 0.51;
        if motion.length_squared() <= 1.0e-7 {
            return motion;
        }
        let game_time = self.world.load().get_world_age();
        let (last_time, mut deltas) = self.piston_deltas.load();
        crate::server::regions::clock::check_past_stamp(
            "entity.piston_deltas",
            last_time,
            game_time,
        );
        if last_time != game_time {
            deltas = Vector3::default();
        }
        let mut limited = Vector3::default();
        if let Some(axis) = [Axis::X, Axis::Y, Axis::Z]
            .into_iter()
            .find(|&axis| motion.get_axis(axis) != 0.0)
        {
            let before = deltas.get_axis(axis);
            let total = (motion.get_axis(axis) + before).clamp(-TICK_MOVEMENT, TICK_MOVEMENT);
            deltas.set_axis(axis, total);
            if (total - before).abs() > f64::from(1.0e-5f32) {
                limited.set_axis(axis, total - before);
            }
        }
        self.piston_deltas.store((game_time, deltas));
        limited
    }

    /// The emission part of vanilla `Entity.move` for movement the client already resolved,
    /// which is how players move.
    pub fn emit_client_movement(&self, caller: &dyn EntityBase, movement: Vector3<f64>) {
        let (effect_pos, _, effect_state) = self.get_block_with_y_offset(0.2);
        self.emit_movement(caller, movement, &effect_pos, effect_state);
    }

    fn emit_movement(
        &self,
        caller: &dyn EntityBase,
        movement: Vector3<f64>,
        effect_pos: &BlockPos,
        effect_state: &'static BlockState,
    ) {
        let emission = caller.movement_emission();
        if emission.emits_anything() && !caller.is_passenger() {
            self.apply_movement_emission(caller, emission, movement, effect_pos, effect_state);
        }
    }

    /// Vanilla `applyMovementEmissionAndPlaySound`.
    fn apply_movement_emission(
        &self,
        caller: &dyn EntityBase,
        emission: MovementEmission,
        movement: Vector3<f64>,
        effect_pos: &BlockPos,
        effect_state: &'static BlockState,
    ) {
        let moved_distance = (movement.length() * 0.6) as f32;
        let horizontal_moved_distance = (movement.horizontal_length() * 0.6) as f32;
        let supporting_pos = self.get_pos_with_y_offset(1.0e-5).0;
        let (supporting_block, supporting_state) =
            self.world.load().get_block_and_state(&supporting_pos);
        let climbing = Self::is_state_climbable(supporting_block);
        self.move_dist.store(
            self.move_dist.load()
                + if climbing {
                    moved_distance
                } else {
                    horizontal_moved_distance
                },
        );
        self.fly_dist.store(self.fly_dist.load() + moved_distance);

        if self.move_dist.load() > self.next_step.load() && !supporting_state.is_air() {
            let only_effect_state = supporting_pos == *effect_pos;
            let mut produced_side_effects = self.vibration_and_sound_effects_from_block(
                caller,
                effect_pos,
                effect_state,
                emission.emits_sounds(),
                only_effect_state,
                movement,
            );
            if !only_effect_state {
                produced_side_effects |= self.vibration_and_sound_effects_from_block(
                    caller,
                    &supporting_pos,
                    supporting_state,
                    false,
                    emission.emits_events(),
                    movement,
                );
            }

            if produced_side_effects {
                self.next_step.store(caller.next_step());
            } else if self.is_in_water() {
                self.next_step.store(caller.next_step());
                if emission.emits_sounds() {
                    self.water_swim_sound(caller);
                }
                if emission.emits_events() {
                    self.emit_own_game_event(caller, GameEvent::Swim);
                }
            }
        } else if supporting_state.is_air() && caller.is_flapping() {
            // Vanilla `processFlappingMovement`.
            caller.on_flap();
            if emission.emits_events() {
                self.emit_own_game_event(caller, GameEvent::Flap);
            }
        }
    }

    /// Vanilla `isStateClimbable`.
    fn is_state_climbable(block: &Block) -> bool {
        block.has_tag(&tag::Block::MINECRAFT_CLIMBABLE) || block == &Block::POWDER_SNOW
    }

    /// Vanilla `vibrationAndSoundEffectsFromBlock`.
    fn vibration_and_sound_effects_from_block(
        &self,
        caller: &dyn EntityBase,
        pos: &BlockPos,
        state: &'static BlockState,
        should_sound: bool,
        should_vibrate: bool,
        movement: Vector3<f64>,
    ) -> bool {
        if state.is_air() {
            return false;
        }
        let climbable = Self::is_state_climbable(state.id.to_block());
        let crouching = self.pose.load() == EntityPose::Crouching;
        if !(self.on_ground.load(Ordering::Relaxed)
            || climbable
            || crouching && movement.y == 0.0
            || caller.is_on_rails())
            || self.is_swimming()
        {
            return false;
        }
        if should_sound {
            caller.play_step_sound(pos, state);
            if self.should_play_amethyst_step_sound(state) {
                self.play_amethyst_step_sound(caller);
            }
        }
        if should_vibrate {
            self.world.load().emit_game_event_at(
                GameEvent::Step,
                self.pos.load(),
                state.id,
                Some(caller),
            );
        }
        true
    }

    fn should_play_amethyst_step_sound(&self, state: &BlockState) -> bool {
        state
            .id
            .to_block()
            .has_tag(&tag::Block::MINECRAFT_CRYSTAL_SOUND_BLOCKS)
            && self.tick_count.load(Ordering::Relaxed)
                >= self.last_crystal_sound_play_tick.load(Ordering::Relaxed) + 20
    }

    /// Vanilla `playAmethystStepSound`.
    fn play_amethyst_step_sound(&self, caller: &dyn EntityBase) {
        let tick_count = self.tick_count.load(Ordering::Relaxed);
        let ticks_since = tick_count - self.last_crystal_sound_play_tick.load(Ordering::Relaxed);
        let intensity = (self.crystal_sound_intensity.load() * 0.997f64.powi(ticks_since) as f32
            + 0.07)
            .min(1.0);
        self.crystal_sound_intensity.store(intensity);
        let pitch = (intensity * rand::random::<f32>()).mul_add(1.2, 0.5);
        let volume = intensity.mul_add(1.2, 0.1);
        caller.play_entity_sound(Sound::BlockAmethystBlockChime, volume, pitch);
        self.last_crystal_sound_play_tick
            .store(tick_count, Ordering::Relaxed);
    }

    /// Vanilla `getPrimaryStepSoundBlockPos`: the block above when it sounds from inside, like snow.
    pub fn get_primary_step_sound_block_pos(&self, affecting_pos: &BlockPos) -> BlockPos {
        let above_pos = affecting_pos.up();
        let above = self.world.load().get_block_state(&above_pos).id.to_block();
        if above.has_tag(&tag::Block::MINECRAFT_INSIDE_STEP_SOUND_BLOCKS)
            || above.has_tag(&tag::Block::MINECRAFT_COMBINATION_STEP_SOUND_BLOCKS)
        {
            above_pos
        } else {
            *affecting_pos
        }
    }

    /// Vanilla `waterSwimSound`: louder the faster the entity, or its controlling rider, swims.
    pub fn water_swim_sound(&self, caller: &dyn EntityBase) {
        let rider = caller.get_controlling_passenger();
        let (velocity, volume_modifier) = rider.as_ref().map_or_else(
            || (self.velocity.load(), 0.35),
            |rider| (rider.get_entity().velocity.load(), 0.4),
        );
        let speed = (velocity.x * velocity.x * 0.2
            + velocity.y * velocity.y
            + velocity.z * velocity.z * 0.2)
            .sqrt() as f32;
        caller.play_swim_sound((speed * volume_modifier).min(1.0));
    }

    /// The base `Entity.doWaterSplashEffect`. Clients spawn the bubble and splash particles
    /// themselves.
    pub fn water_splash_effect(&self, caller: &dyn EntityBase) {
        let rider = caller.get_controlling_passenger();
        let (velocity, volume_modifier) = rider.as_ref().map_or_else(
            || (self.velocity.load(), 0.2),
            |rider| (rider.get_entity().velocity.load(), 0.9),
        );
        let speed = ((velocity.x * velocity.x * 0.2
            + velocity.y * velocity.y
            + velocity.z * velocity.z * 0.2)
            .sqrt() as f32
            * volume_modifier)
            .min(1.0);
        let sound = if speed < 0.25 {
            caller.get_swim_splash_sound()
        } else {
            caller.get_swim_high_speed_splash_sound()
        };
        if let Some(sound) = sound {
            let pitch = (rand::random::<f32>() - rand::random::<f32>()).mul_add(0.4, 1.0);
            caller.play_entity_sound(sound, speed, pitch);
        }
        self.emit_own_game_event(caller, GameEvent::Splash);
    }

    /// Vanilla `gameEvent(event)`: at the entity, with itself as the source.
    pub(crate) fn emit_own_game_event(&self, caller: &dyn EntityBase, event: GameEvent) {
        self.world.load().emit_game_event_with_context(
            event.name(),
            self.pos.load(),
            &crate::world::game_event::GameEventContext {
                source_entity: Some(caller),
            },
        );
    }

    pub fn push_out_of_blocks(&self, center_pos: Vector3<f64>) {
        let block_pos = BlockPos::floored_v(center_pos);

        let delta = center_pos.sub(&block_pos.0.to_f64());

        let mut min_dist = f64::MAX;

        let mut direction = BlockDirection::Up;

        for dir in BlockDirection::all() {
            if dir == BlockDirection::Down {
                continue;
            }

            let offset = dir.to_offset();

            if self
                .world
                .load()
                .get_block_state(&block_pos.offset(offset))
                .is_full_cube()
            {
                continue;
            }

            let component = delta.get_axis(dir.to_axis().into());

            let dist = if dir.positive() {
                1.0 - component
            } else {
                component
            };

            if dist < min_dist {
                min_dist = dist;

                direction = dir;
            }
        }

        // TODO: vanilla rolls from the entity `random`; same odds, not seed-reproducible.
        let amplitude = rand::random::<f64>().mul_add(PUSH_OUT_RANDOM_SPEED, PUSH_OUT_MIN_SPEED);

        let axis = direction.to_axis().into();

        let sign = if direction.positive() { 1.0 } else { -1.0 };

        let mut velo = self.velocity.load();

        velo = velo * 0.75;

        velo.set_axis(axis, sign * amplitude);

        self.velocity.store(velo);
    }

    /// Vanilla `Entity.handlePortal`. Returns the trip if the entity starts to travel.
    #[expect(clippy::too_many_lines)]
    fn tick_portal(&self, caller: &dyn EntityBase) -> Option<PortalTrip> {
        if self.portal_cooldown.load(Ordering::Relaxed) > 0 {
            self.portal_cooldown.fetch_sub(1, Ordering::Relaxed);
        }
        let Ok(mut manager_guard) = self.portal_manager.try_lock() else {
            return None;
        };
        let mut should_remove = false;
        let mut travels_by = None;
        let mut end_gateway = None;
        // Paper `canUsePortal(false)` (Entity.java:3529, 4277-4279): not a passenger and alive
        // (`LivingEntity.isAlive` also needs health). Paper does not even call `handlePortal`
        // for a dead non-player (`postTick`, Entity.java:933-937), and with `false` a passenger's
        // processor only loses `insidePortalThisTick`.
        let alive = caller
            .get_living_entity()
            .map_or_else(|| self.is_alive(), LivingEntity::is_alive);
        let can_use_portal = !self.has_vehicle() && alive;
        if let Some(portal_processor) = manager_guard.as_mut() {
            if portal_processor.process_portal_teleportation(
                &self.world.load(),
                caller,
                can_use_portal,
            ) {
                self.portal_cooldown
                    .store(self.default_portal_cooldown(), Ordering::Relaxed);
                end_gateway = (portal_processor.portal_type == PortalType::EndGateway)
                    .then_some(portal_processor.entry_position);

                let world_clone = self.world.load_full();
                let portal_type = portal_processor.portal_type;
                let dest_world_opt = portal_processor.destination_world.clone();
                let src_portal = portal_processor.source_portal.clone();
                let entity_id = self.entity_id;
                let yaw = self.yaw.load();

                if end_gateway.is_none()
                    && let Some(server) = world_clone.server.upgrade()
                {
                    if let Some(copy) = caller.portal_copy() {
                        travels_by = send_portal_copy(
                            &server,
                            &world_clone,
                            copy,
                            portal_type,
                            dest_world_opt,
                            src_portal,
                        );
                        // Vanilla `handlePortal` keeps its processor until it expires.
                        return travels_by;
                    }
                    travels_by = Some(PortalTrip {
                        portal_type,
                        from_or_to_end: crosses_the_end(&world_clone, &dest_world_opt),
                        copy: None,
                    });
                    let server_for_portal = server.clone();
                    server.spawn_task(async move {
                        let Some(entity_arc) = world_clone.get_entity_by_id(entity_id) else {
                            return;
                        };
                        let transition = portal_type
                            .get_portal_destination(
                                &world_clone,
                                dest_world_opt,
                                entity_arc.as_ref(),
                                src_portal.as_ref(),
                                false,
                            )
                            .await
                            .filter(|transition| {
                                world_clone.allows_portal_to(&transition.new_world)
                            });

                        // S8: the teleport itself is one core root (FINAL §3.11 "portal travel");
                        // the destination search above ran without the main token (deferred,
                        // impl_S8.md), the moves borrow source and destination lazily.
                        let manager = &server_for_portal.plugin_manager;
                        manager
                            .run_as_core_root_async(async {
                                if let Some(transition) = transition {
                                    // Borrowed up front (S8 review fix): the source region must
                                    // not tick the entity or its riders while the root moves them.
                                    crate::world::World::borrow_for_teleport(
                                        &entity_arc,
                                        &transition.new_world,
                                        transition.position,
                                    );
                                    let mut dest_world = transition.new_world.clone();
                                    let mut yaw_val = transition.yaw;
                                    let pitch = transition.pitch;
                                    let mut teleport_pos = transition.position;
                                    let player_riders: Vec<_> =
                                        r#type::self_and_passengers(&entity_arc)
                                            .into_iter()
                                            .skip(1)
                                            .filter(|rider| rider.get_player().is_some())
                                            .collect();

                                    // Teleport the main entity
                                    let cause = match portal_type {
                                        PortalType::Nether => TeleportCause::NetherPortal,
                                        PortalType::End => TeleportCause::EndPortal,
                                        PortalType::EndGateway => TeleportCause::EndGateway,
                                    };
                                    // Paper fires EntityPortalExitEvent in Entity.teleport, which
                                    // players override.
                                    if entity_arc.get_player().is_some() {
                                        if !entity_arc.teleport_with_cause(
                                            teleport_pos,
                                            yaw_val,
                                            pitch,
                                            dest_world.clone(),
                                            cause,
                                        ) {
                                            return;
                                        }
                                    } else {
                                        // The passengers follow the transition the listeners left.
                                        let Some(arrival) = portal_exit::teleport_through_portal(
                                            entity_arc.as_ref(),
                                            teleport_pos,
                                            yaw_val,
                                            pitch,
                                            dest_world.clone(),
                                            None,
                                        ) else {
                                            return;
                                        };
                                        dest_world = arrival.world;
                                        teleport_pos = arrival.position;
                                        yaw_val = arrival.yaw;
                                    }
                                    transition.place_portal_ticket();
                                    if entity_arc.get_entity().is_removed() {
                                        for rider in player_riders {
                                            rider.teleport_with_cause(
                                                teleport_pos,
                                                None,
                                                None,
                                                dest_world.clone(),
                                                cause,
                                            );
                                        }
                                        return;
                                    }

                                    // Teleport all passengers recursively along with the vehicle
                                    let yaw_delta = yaw_val.map(|y| y - yaw);
                                    Self::teleport_passengers_recursive(
                                        entity_arc.get_entity(),
                                        teleport_pos,
                                        yaw_delta,
                                        &dest_world,
                                        cause,
                                    );
                                }
                            })
                            .await;
                    });
                }
            } else if portal_processor.portal_time == 0 {
                should_remove = true;
            }
        }
        if should_remove {
            *manager_guard = None;
        }
        // The events see the portal processor, so it is unlocked first.
        drop(manager_guard);
        if let Some(entry) = end_gateway {
            // Same world, no copy: the entity itself goes, at once (Entity.handlePortal).
            portal_exit::travel_through_end_gateway(caller, entry);
        }
        travels_by
    }

    /// Recursively teleports all passengers (and their passengers) to the destination
    fn teleport_passengers_recursive(
        entity: &Self,
        position: Vector3<f64>,
        yaw_delta: Option<f32>,
        dest_world: &Arc<World>,
        cause: TeleportCause,
    ) {
        let passengers = entity
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for passenger in passengers {
            let passenger_entity = passenger.get_entity();
            // Vanilla leaves the passengers' own portal cooldown alone.
            let passenger_yaw = yaw_delta.map(|delta| passenger_entity.yaw.load() + delta);

            // Get nested passengers before teleporting
            let nested_passengers = passenger_entity
                .passengers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();

            passenger.teleport_with_cause(position, passenger_yaw, None, dest_world.clone(), cause);

            // Recursively teleport nested passengers
            for nested in nested_passengers {
                let nested_entity = nested.get_entity();
                Self::teleport_passengers_recursive(
                    nested_entity,
                    position,
                    yaw_delta,
                    dest_world,
                    cause,
                );
            }
        }
    }

    /// Vanilla `setAsInsidePortal` for the portal block `portal_type` at `pos`, leading to
    /// `portal_world`.
    pub fn try_use_portal(&self, portal_world: Arc<World>, pos: BlockPos, portal_type: PortalType) {
        // Passengers don't teleport independently - they wait for their vehicle
        if self.has_vehicle() || !self.is_alive() {
            return;
        }
        let world = self.world.load();
        if world.cancelled_by_plugin(|| {
            crate::plugin::api::events::entity::entity_portal_enter::EntityPortalEnterEvent {
                entity_id: self.entity_id,
                location: pos,
                portal_type: match portal_type {
                    PortalType::Nether => "NETHER",
                    PortalType::End => "ENDER",
                    PortalType::EndGateway => "END_GATEWAY",
                },
                cancelled: false,
            }
        }) {
            return;
        }

        if self.portal_cooldown.load(Ordering::Relaxed) > 0 {
            self.portal_cooldown
                .store(self.default_portal_cooldown(), Ordering::Relaxed);
            return;
        }

        let Some(server) = portal_world.server.upgrade() else {
            return;
        };

        if (portal_world.dimension == Dimension::THE_NETHER && !server.basic_config.allow_nether)
            || (portal_world.dimension == Dimension::THE_END && !server.basic_config.allow_end)
        {
            return;
        }

        let mut manager = self
            .portal_manager
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let world = self.world.load();
        // Vanilla `setAsInsidePortal`: another portal block (`isSamePortal`) starts over. The
        // kind is the block's, not the dimension's: a nether portal in the End is a nether
        // portal (vanilla `NetherPortalBlock` leads from there to the Nether).
        if manager
            .as_ref()
            .is_some_and(|manager| manager.portal_type != portal_type)
        {
            *manager = None;
        }
        if manager.is_none() {
            let mut new_manager = PortalProcessor::new(portal_type, pos, portal_world);

            let (block, state) = world.get_block_and_state(&pos);
            let source_axis = (block == &pumpkin_data::Block::NETHER_PORTAL).then(|| {
                let props = <pumpkin_data::block_properties::NetherPortalLikeProperties as pumpkin_data::block_properties::BlockProperties>::from_state_id(state.id, block);
                props.axis
            });

            if let Some(axis) = source_axis
                && let Some(portal) = NetherPortal::get_on_axis(&world, &pos, axis)
                && portal.was_already_valid()
            {
                new_manager.set_source_portal(SourcePortalInfo {
                    lower_corner: portal.lower_corner(),
                    axis: portal.axis(),
                    width: portal.width(),
                    height: portal.height(),
                });
            }

            *manager = Some(new_manager);
        } else if let Some(manager) = manager.as_mut()
            && !manager.inside_portal_this_tick
        {
            // Vanilla: the first portal block touched in a tick is the entry position.
            manager.entry_position = pos;
            manager.inside_portal_this_tick = true;
            if manager.source_portal.is_none() {
                let (block, state) = world.get_block_and_state(&pos);
                if block == &pumpkin_data::Block::NETHER_PORTAL {
                    let props = <pumpkin_data::block_properties::NetherPortalLikeProperties as pumpkin_data::block_properties::BlockProperties>::from_state_id(state.id, block);
                    if let Some(portal) = NetherPortal::get_on_axis(&world, &pos, props.axis)
                        && portal.was_already_valid()
                    {
                        manager.set_source_portal(SourcePortalInfo {
                            lower_corner: portal.lower_corner(),
                            axis: portal.axis(),
                            width: portal.width(),
                            height: portal.height(),
                        });
                    }
                }
            }
        }
    }

    /// Extinguishes this entity.
    pub fn extinguish(&self) {
        self.fire_ticks.store(0, Ordering::Relaxed);
    }

    /// Maximum freeze ticks (7 seconds at 20 tps)
    pub const MAX_FROZEN_TICKS: i32 = 140;

    /// Freeze damage is dealt every 40 ticks when fully frozen
    const FREEZE_DAMAGE_INTERVAL: i32 = 40;

    /// Check if the entity is currently in powder snow.
    ///
    /// The flag is reset at the start of each tick and set while processing
    /// block collisions for the current tick.
    pub fn is_in_powder_snow(&self) -> bool {
        self.is_in_powder_snow.load(Ordering::Relaxed)
    }

    /// Check if this entity type is immune to freezing
    pub fn is_freeze_immune(&self) -> bool {
        self.entity_type
            .has_tag(&tag::EntityType::MINECRAFT_FREEZE_IMMUNE_ENTITY_TYPES)
    }

    /// Mirrors vanilla `LivingEntity#canFreeze`: spectators and entities wearing
    /// freeze-immune wearables (e.g. leather armor) cannot freeze.
    fn can_freeze(&self, caller: &dyn EntityBase) -> bool {
        if caller.get_mob().is_some_and(|mob| !mob.mob_can_freeze()) {
            return false;
        }

        if caller.is_spectator() || self.is_freeze_immune() {
            return false;
        }

        let Some(living) = caller.get_living_entity() else {
            return true;
        };

        if let Ok(equipment) = living.entity_equipment.try_lock() {
            for (slot, stack) in &equipment.equipment {
                if (*slot == EquipmentSlot::HEAD
                    || *slot == EquipmentSlot::CHEST
                    || *slot == EquipmentSlot::LEGS
                    || *slot == EquipmentSlot::FEET)
                    && stack
                        .get_item()
                        .has_tag(&tag::Item::MINECRAFT_FREEZE_IMMUNE_WEARABLES)
                {
                    return false;
                }
            }
        }

        true
    }

    /// Ticks the frozen state of the entity.
    /// In powder snow and freezeable: `frozen_ticks` increases by 1 (up to `MAX_FROZEN_TICKS`)
    /// Otherwise: `frozen_ticks` decreases by 2 (down to 0)
    /// When fully frozen, deals 1 damage every 40 ticks
    pub fn tick_frozen(&self, caller: &dyn EntityBase) {
        let can_freeze = self.can_freeze(caller);
        let in_powder_snow = self.is_in_powder_snow();
        let old_frozen_ticks = self.frozen_ticks.load(Ordering::Relaxed);

        let new_frozen_ticks = if in_powder_snow && can_freeze {
            // Increase frozen ticks when in powder snow
            (old_frozen_ticks + 1).min(Self::MAX_FROZEN_TICKS)
        } else {
            // Vanilla: thaw whenever not in powder snow OR when freezing is prevented
            (old_frozen_ticks - 2).max(0)
        };

        // Only update and send metadata if the value changed
        if new_frozen_ticks != old_frozen_ticks {
            self.frozen_ticks.store(new_frozen_ticks, Ordering::Relaxed);
            let mut bedrock_meta = SyncedActorDataList::new();
            bedrock_meta.set(
                entity_data_key::FREEZING_EFFECT_STRENGTH,
                MetadataValue::Float(new_frozen_ticks as f32),
            );
            self.set_synced_data(
                tracked_data::entity::DATA_TICKS_FROZEN,
                VarInt(new_frozen_ticks),
            );
            self.send_bedrock_actor_data(&bedrock_meta);
        }

        // Vanilla parity: full-freeze damage is tick-phase based.
        if can_freeze
            && new_frozen_ticks >= Self::MAX_FROZEN_TICKS
            && self.tick_count.load(Ordering::Relaxed) % Self::FREEZE_DAMAGE_INTERVAL == 0
        {
            let world = self.world.load_full();
            if world.level_info.load().game_rules.freeze_damage
                && let Some(entity) = world.get_entity_by_id(self.entity_id)
            {
                entity.damage(entity.as_ref(), 1.0, DamageType::FREEZE);
            }
        }
    }

    /// Sets the number of ticks the entity has been frozen.
    pub fn set_frozen_ticks(&self, ticks: i32) {
        let new_frozen_ticks = ticks.clamp(0, Self::MAX_FROZEN_TICKS);
        self.frozen_ticks.store(new_frozen_ticks, Ordering::Relaxed);
        let mut bedrock_meta = SyncedActorDataList::new();
        bedrock_meta.set(
            entity_data_key::FREEZING_EFFECT_STRENGTH,
            MetadataValue::Float(new_frozen_ticks as f32),
        );
        self.set_synced_data(
            tracked_data::entity::DATA_TICKS_FROZEN,
            VarInt(new_frozen_ticks),
        );
        self.send_bedrock_actor_data(&bedrock_meta);
    }

    /// Returns the number of ticks the entity has been frozen.
    pub fn get_frozen_ticks(&self) -> i32 {
        self.frozen_ticks.load(Ordering::Relaxed)
    }

    /// Sets the `Entity` yaw & pitch rotation
    pub fn set_rotation(&self, yaw: f32, pitch: f32) {
        // TODO
        self.yaw.store(yaw);
        // Java players have no separate head-yaw packet from the client- look yaw is also head yaw.
        // Bedrock `MovePlayer` / `MoveActorDelta` need this field, not only `yaw`.
        self.head_yaw.store(yaw);
        self.set_pitch(pitch);
    }

    pub fn set_pitch(&self, pitch: f32) {
        self.pitch.store(pitch.clamp(-90.0, 90.0) % 360.0);
    }

    /// Removes the `Entity` from their current `World`
    pub fn remove(&self) {
        self.world.load().remove_entity(self);
    }

    /// Paper `Entity.discard(Cause)` / `remove(reason, Cause)`: [`Self::fire_remove_event`], then
    /// [`Self::remove`].
    pub fn remove_with_cause(&self, cause: EntityRemoveCause) {
        self.fire_remove_event(cause);
        self.remove();
    }

    /// Paper `CraftEventFactory.callEntityRemoveEvent` from `Entity.setRemoved`: before the
    /// removal, never for players. Only for an entity that is not removed yet (Pumpkin cannot show
    /// plugins an entity that already left the world). Call it outside entity and world locks.
    pub fn fire_remove_event(&self, cause: EntityRemoveCause) {
        if self.entity_type == &EntityType::PLAYER || self.removal_reason.load().is_some() {
            return;
        }
        self.world.load().plugin_event(|| {
            crate::plugin::api::events::entity::entity_remove::EntityRemoveEvent::with_cause(
                self.entity_id,
                cause,
            )
        });
    }

    /// Vanilla `ClientboundAddEntityPacket(entity, serverEntity)`: tracker, not live.
    /// Players live: tracker skips `send_changes` for them.
    fn spawn_state(&self) -> SpawnState {
        if self.entity_type == &EntityType::PLAYER {
            SpawnState {
                pos: self.pos.load(),
                velocity: self.velocity.load(),
                pitch: pack_degrees(self.pitch.load()),
                yaw: pack_degrees(self.yaw.load()),
                head_yaw: pack_degrees(self.head_yaw.load()),
            }
        } else {
            SpawnState {
                pos: self.last_sent_pos.load(),
                velocity: self.last_sent_velocity.load(),
                pitch: self.last_sent_pitch.load(Relaxed),
                yaw: self.last_sent_yaw.load(Relaxed),
                head_yaw: self.last_sent_head_yaw.load(Relaxed),
            }
        }
    }

    pub fn create_spawn_packet(&self) -> CSpawnEntity {
        let spawn = self.spawn_state();
        CSpawnEntity::new_packed(
            VarInt(self.entity_id),
            self.entity_uuid,
            VarInt(i32::from(self.entity_type.id)),
            spawn.pos,
            spawn.pitch,
            spawn.yaw,
            spawn.head_yaw, // todo: head_yaw and yaw are swapped, find out why
            self.data.load(Relaxed).into(),
            spawn.velocity,
        )
    }

    pub fn width(&self) -> f32 {
        self.entity_dimension.load().width
    }

    pub fn height(&self) -> f32 {
        self.entity_dimension.load().height
    }

    pub fn set_sneaking(&self, sneaking: bool) {
        //assert!(self.sneaking.load(Relaxed) != sneaking);
        self.sneaking.store(sneaking, Relaxed);
        self.set_flag(Flag::Sneaking, sneaking);
    }
    pub fn is_sneaking(&self) -> bool {
        self.sneaking.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn is_swimming(&self) -> bool {
        self.swimming.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn is_visually_swimming(&self) -> bool {
        self.pose.load() == EntityPose::Swimming
    }

    #[must_use]
    pub fn is_in_water(&self) -> bool {
        self.touching_water.load(Ordering::Relaxed)
    }

    /// Vanilla `isInLiquid`
    #[must_use]
    pub fn is_in_liquid(&self) -> bool {
        self.is_in_water() || self.touching_lava.load(Ordering::Relaxed)
    }

    pub fn is_in_water_or_rain(&self) -> bool {
        let world = self.world.load();
        let pos = self.block_pos.load();
        self.is_in_water()
            || world.is_raining_at(&pos)
            || world.is_raining_at(&BlockPos::new(
                pos.0.x,
                self.bounding_box.load().max.y.floor() as i32,
                pos.0.z,
            ))
    }

    #[must_use]
    pub fn is_submerged_in(&self, fluid_to_match: &Fluid) -> bool {
        let pos = self.pos.load();
        let eye_y = pos.y + self.get_eye_height();
        let eye_pos = BlockPos::floored(pos.x, eye_y, pos.z);
        let world = self.world.load();
        let (fluid, state) = world.get_fluid_and_fluid_state(&eye_pos);
        fluid.matches_type(fluid_to_match)
            && eye_y
                <= f64::from(eye_pos.0.y)
                    + f64::from(world.get_fluid_height(&eye_pos, fluid, &state))
    }

    pub fn is_in_clouds(&self) -> bool {
        let world = self.world.load();
        // Fully transparent clouds disable cloud effects (vanilla CLOUD_COLOR.w() == 0.0).
        // Biome-specific cloud height/color overrides remain a parity gap.
        if world
            .dimension
            .cloud_color
            .is_some_and(|color| ((color as u32) >> 24) == 0)
        {
            return false;
        }
        world.dimension.cloud_height.is_some_and(|cloud_height| {
            let y = self.pos.load().y;
            let height = f64::from(self.height());
            let cloud_height = f64::from(cloud_height);
            y + height >= cloud_height && y <= cloud_height + 4.0
        })
    }

    #[must_use]
    pub fn is_above_shape(&self, shape: &BoundingBox, pos: &BlockPos) -> bool {
        self.bounding_box.load().min.y > f64::from(pos.0.y) + shape.max.y - f64::from(1.0e-5f32)
    }

    #[must_use]
    pub fn is_submerged_in_water(&self) -> bool {
        self.is_submerged_in(&Fluid::WATER)
    }

    #[must_use]
    pub fn is_under_water(&self) -> bool {
        self.is_in_water() && self.is_submerged_in_water()
    }

    #[must_use]
    pub fn is_visually_crawling(&self) -> bool {
        self.is_visually_swimming() && !self.is_in_water()
    }

    pub fn set_swimming(&self, swimming: bool) {
        if self.swimming.load(Ordering::Relaxed) != swimming {
            let mut event =
                crate::plugin::api::events::entity::entity_toggle_swim::EntityToggleSwimEvent::new(
                    self.entity_id,
                    swimming,
                );
            if let Some(server) = self.world.load().server.upgrade() {
                event = server.plugin_manager.fire_blocking(&server, event);
            }
            if event.cancelled {
                return;
            }
            self.swimming.store(event.is_swimming, Relaxed);
            self.set_flag(Flag::Swimming, event.is_swimming);
        }
    }

    /// Sets whether the entity is invisible and sends updated metadata.
    pub fn set_invisible(&self, invisible: bool) {
        if self.invisible.load(Ordering::Relaxed) != invisible {
            self.invisible.store(invisible, Relaxed);
            self.set_flag(Flag::Invisible, invisible);
        }
    }

    pub fn set_glowing(&self, glowing: bool) {
        self.has_glowing_tag.store(glowing, Ordering::Relaxed);
        self.update_glowing_flag();
    }

    pub fn set_glowing_from_effect(&self, glowing: bool) {
        self.glowing_from_effect.store(glowing, Ordering::Relaxed);
        self.update_glowing_flag();
    }

    fn update_glowing_flag(&self) {
        let glowing = self.has_glowing_tag.load(Ordering::Relaxed)
            || self.glowing_from_effect.load(Ordering::Relaxed);
        if self.glowing.load(Ordering::Relaxed) != glowing {
            self.glowing.store(glowing, Ordering::Relaxed);
            self.set_flag(Flag::Glowing, glowing);
        }
    }

    /// Sets whether the entity is on fire for visual and damage purposes. This is separate from `fire_ticks` which tracks the damage aspect of being on fire.
    pub fn set_on_fire(&self, on_fire: bool) {
        if self.has_visual_fire.load(Ordering::Relaxed) != on_fire {
            self.has_visual_fire.store(on_fire, Ordering::Relaxed);
            self.set_flag(Flag::OnFire, on_fire);
        }
    }

    #[must_use]
    pub fn get_y(&self, height_fraction: f64) -> f64 {
        f64::from(self.entity_dimension.load().height).mul_add(height_fraction, self.pos.load().y)
    }

    #[must_use]
    pub fn is_on_fire(&self) -> bool {
        // The synced flag only counts on the client.
        !self.is_fire_immune() && self.fire_ticks.load(Ordering::Relaxed) > 0
    }

    pub fn get_horizontal_facing(&self) -> HorizontalFacing {
        let yaw = self.yaw.load();
        // Use vanilla's formula: floor(angle / 90.0 + 0.5) & 3
        let quarter_turns = ((yaw / 90.0) + 0.5).floor() as i32 & 3;
        match quarter_turns {
            0 => HorizontalFacing::South,
            1 => HorizontalFacing::West,
            2 => HorizontalFacing::North,
            _ => HorizontalFacing::East,
        }
    }

    pub fn get_rotation_16(&self) -> u8 {
        let adjusted_yaw = self.yaw.load().rem_euclid(360.0);

        ((adjusted_yaw / 22.5).round() as u8) % 16
    }

    pub fn get_flipped_rotation_16(&self) -> u8 {
        (self.get_rotation_16() + 8) % 16
    }

    pub fn get_facing(&self) -> Facing {
        let pitch = self.pitch.load().to_radians();
        let yaw = -self.yaw.load().to_radians();

        let (sin_p, cos_p) = pitch.sin_cos();
        let (sin_y, cos_y) = yaw.sin_cos();

        let x = sin_y * cos_p;
        let y = -sin_p;
        let z = cos_y * cos_p;

        let ax = x.abs();
        let ay = y.abs();
        let az = z.abs();

        if ax > ay && ax > az {
            if x > 0.0 { Facing::East } else { Facing::West }
        } else if ay > ax && ay > az {
            if y > 0.0 { Facing::Up } else { Facing::Down }
        } else if z > 0.0 {
            Facing::South
        } else {
            Facing::North
        }
    }

    pub fn get_entity_facing_order(&self) -> [Facing; 6] {
        let pitch = self.pitch.load().to_radians();
        let yaw = -self.yaw.load().to_radians();

        let sin_p = pitch.sin();
        let cos_p = pitch.cos();
        let sin_y = yaw.sin();
        let cos_y = yaw.cos();

        let east_west = if sin_y > 0.0 {
            Facing::East
        } else {
            Facing::West
        };
        let up_down = if sin_p < 0.0 {
            Facing::Up
        } else {
            Facing::Down
        };
        let south_north = if cos_y > 0.0 {
            Facing::South
        } else {
            Facing::North
        };

        let x_axis = sin_y.abs();
        let y_axis = sin_p.abs();
        let z_axis = cos_y.abs();
        let x_weight = x_axis * cos_p;
        let z_weight = z_axis * cos_p;

        let (first, second, third) = if x_axis > z_axis {
            if y_axis > x_weight {
                (up_down, east_west, south_north)
            } else if z_weight > y_axis {
                (east_west, south_north, up_down)
            } else {
                (east_west, up_down, south_north)
            }
        } else if y_axis > z_weight {
            (up_down, south_north, east_west)
        } else if x_weight > y_axis {
            (south_north, east_west, up_down)
        } else {
            (south_north, up_down, east_west)
        };

        [
            first,
            second,
            third,
            third.opposite(),
            second.opposite(),
            first.opposite(),
        ]
    }

    pub fn set_sprinting(&self, sprinting: bool) {
        //assert!(self.sprinting.load(Relaxed) != sprinting);
        self.sprinting.store(sprinting, Relaxed);
        self.set_flag(Flag::Sprinting, sprinting);
    }

    pub fn is_sprinting(&self) -> bool {
        self.sprinting.load(Ordering::Relaxed)
    }
    pub fn set_fall_flying(&self, fall_flying: bool) {
        self.fall_flying.store(fall_flying, Relaxed);
        self.set_flag(Flag::FallFlying, fall_flying);
    }

    /// Vanilla `stopFallFlying`: always resends the flag, so a client that predicted gliding is corrected
    pub fn stop_fall_flying(&self) {
        let mask = 1i8 << Flag::FallFlying as u8;
        self.set_synced_data(
            tracked_data::entity::DATA_SHARED_FLAGS_ID,
            self.flags.load(Relaxed) | mask,
        );
        self.set_fall_flying(false);
    }
    pub fn is_fall_flying(&self) -> bool {
        self.fall_flying.load(Ordering::Relaxed)
    }

    fn set_flag(&self, flag: Flag, value: bool) {
        let index = flag as u8;
        let mask = (1i8).wrapping_shl(index as u32);
        let new_je_flags = if value {
            self.flags.fetch_or(mask, Ordering::Relaxed) | mask
        } else {
            self.flags.fetch_and(!mask, Ordering::Relaxed) & !mask
        };

        self.set_synced_data(tracked_data::entity::DATA_SHARED_FLAGS_ID, new_je_flags);

        if let Some(bedrock_flag) = flag.to_bedrock() {
            self.set_bedrock_flag(bedrock_flag, value);
        }
    }

    /// Sets an actor flag only Bedrock has and sends the flag words to Bedrock viewers.
    pub fn set_bedrock_flag(&self, bedrock_flag: u32, value: bool) {
        self.init_bedrock_flags();
        let (key, index) = if bedrock_flag >= 64 {
            (entity_data_key::FLAGS_TWO, (bedrock_flag - 64) as u8)
        } else {
            (entity_data_key::FLAGS, bedrock_flag as u8)
        };

        if value {
            let mask = 1i64 << index;
            if key == entity_data_key::FLAGS {
                self.bedrock_flags.fetch_or(mask, Ordering::Relaxed);
            } else {
                self.bedrock_flags_two.fetch_or(mask, Ordering::Relaxed);
            }
        } else {
            let mask = !(1i64 << index);
            if key == entity_data_key::FLAGS {
                self.bedrock_flags.fetch_and(mask, Ordering::Relaxed);
            } else {
                self.bedrock_flags_two.fetch_and(mask, Ordering::Relaxed);
            }
        }

        let world = self.world.load();
        let chunk_pos = self.chunk_pos.load();
        let mut metadata = SyncedActorDataList(std::collections::HashMap::new());
        metadata.set(
            entity_data_key::FLAGS,
            MetadataValue::Int64(self.bedrock_flags.load(Ordering::Relaxed)),
        );
        metadata.set(
            entity_data_key::FLAGS_TWO,
            MetadataValue::Int64(self.bedrock_flags_two.load(Ordering::Relaxed)),
        );
        let packet = CSetActorData {
            target_runtime_id: VarULong(self.entity_id as u64),
            actor_data: metadata,
            synced_properties: PropertySyncData {
                int_entries_list: std::collections::HashMap::new(),
                float_entries_list: std::collections::HashMap::new(),
            },
            tick: VarULong(0),
        };
        world.broadcast_to_chunk_bedrock(chunk_pos, &packet);
    }

    /// Plays sound at this entity's position with the entity's sound category
    pub fn play_sound(&self, sound: Sound) {
        self.world
            .load()
            .play_sound(sound, SoundCategory::Neutral, &self.pos.load());
    }

    pub fn set_synced_data<T: MetadataSerializer + Clone + Send + Sync + 'static>(
        &self,
        tracked: pumpkin_data::tracked_data::TrackedData,
        value: T,
    ) -> bool {
        // Sent by the tracker at end of tick, vanilla `sendDirtyEntityData`.
        self.synched_data.set(tracked, value)
    }

    pub fn send_bedrock_actor_data(&self, bedrock_meta: &SyncedActorDataList) {
        let world = self.world.load();

        if let Some(tracked) = world.entity_tracker.get_tracked_entity(self.entity_id) {
            let self_bedrock = tracked
                .entity
                .get_player()
                .and_then(|p| match p.client.as_ref() {
                    ClientPlatform::Bedrock(client) => Some(client),
                    ClientPlatform::Java(_) | ClientPlatform::SimulatedPlayer(_) => None,
                });
            if !tracked.has_bedrock_watchers() && self_bedrock.is_none() {
                return;
            }
            let packet = CSetActorData {
                target_runtime_id: VarULong(self.entity_id as u64),
                actor_data: SyncedActorDataList(bedrock_meta.0.clone()),
                synced_properties: PropertySyncData {
                    int_entries_list: std::collections::HashMap::new(),
                    float_entries_list: std::collections::HashMap::new(),
                },
                tick: VarULong(0),
            };
            tracked.send_to_tracking_players_bedrock(&packet, &world);
            if let Some(client) = self_bedrock
                && let Ok(packet_data) = client.serialize_packet(&packet)
            {
                client.try_enqueue_packet(packet_data);
            }
            return;
        }

        let players = world.players.load();
        let chunk_pos = self.chunk_pos.load();
        let mut bedrock_recipients = Vec::new();
        for player in players.iter() {
            if player
                .watched_section
                .load()
                .is_within_distance(chunk_pos.x, chunk_pos.y)
                && let ClientPlatform::Bedrock(client) = player.client.as_ref()
            {
                bedrock_recipients.push(client);
            }
        }
        if bedrock_recipients.is_empty() {
            return;
        }

        let packet = CSetActorData {
            target_runtime_id: VarULong(self.entity_id as u64),
            actor_data: SyncedActorDataList(bedrock_meta.0.clone()),
            synced_properties: PropertySyncData {
                int_entries_list: std::collections::HashMap::new(),
                float_entries_list: std::collections::HashMap::new(),
            },
            tick: VarULong(0),
        };
        for recipient in bedrock_recipients {
            if let Ok(packet_data) = recipient.serialize_packet(&packet) {
                recipient.try_enqueue_packet(packet_data);
            }
        }
    }

    fn send_java_metadata_packet(&self, world: &World, packet: &CSetEntityMetadata) {
        if let Some(tracked) = world.entity_tracker.get_tracked_entity(self.entity_id) {
            tracked.send_to_tracking_players(packet, world);
            if let Some(player) = tracked.entity.get_player() {
                player.try_send_client_packet(packet);
            } else if self.entity_type == &EntityType::PLAYER
                && let Some(player) = world.get_player_by_id(self.entity_id)
            {
                player.try_send_client_packet(packet);
            }
        } else {
            let players = world.players.load();
            let chunk_pos = self.chunk_pos.load();
            World::broadcast_java_players(
                packet,
                players.iter().filter(|player| {
                    player.entity_id() == self.entity_id
                        || player
                            .watched_section
                            .load()
                            .is_within_distance(chunk_pos.x, chunk_pos.y)
                }),
            );
        }
    }

    /// Sends the given metadata entries to this entity's viewers, and the matching
    /// actor data to the Bedrock ones when `bedrock_meta` is given.
    pub fn send_meta_data<T: MetadataSerializer>(
        &self,
        meta: &[Metadata<T>],
        bedrock_meta: Option<&SyncedActorDataList>,
    ) {
        let world = self.world.load();
        let version = CURRENT_MC_VERSION;
        let mut buf = Vec::new();
        for m in meta {
            let _ = m.write(&mut buf, &version);
        }
        if !buf.is_empty() {
            buf.put_u8(255);
            let packet = CSetEntityMetadata::new(self.entity_id.into(), buf.into());
            self.send_java_metadata_packet(&world, &packet);
        }

        if let Some(bedrock_meta) = bedrock_meta {
            self.send_bedrock_actor_data(bedrock_meta);
        }
    }

    /// Sends the synced values that changed since the last call to this entity's
    /// viewers, and does nothing when none did.
    pub fn send_dirty_entity_data(&self) {
        if !self.synched_data.is_dirty() {
            return;
        }

        let world = self.world.load();

        // Unwatched, skip the player scan.
        if self.entity_type != &EntityType::PLAYER
            && world
                .entity_tracker
                .get_tracked_entity(self.entity_id)
                .is_some_and(|tracked| !tracked.has_viewers())
        {
            self.synched_data.clear_dirty();
            return;
        }

        let version = CURRENT_MC_VERSION;
        if let Some(buf) = self.synched_data.pack_dirty_for_version(&version) {
            let packet = CSetEntityMetadata::new(self.entity_id.into(), buf);
            self.send_java_metadata_packet(&world, &packet);
        }
        self.synched_data.clear_dirty();
    }

    /// Resends every non-default synced value of this entity to its viewers, the entity
    /// itself included when it is a player.
    ///
    /// Clients discard the entity data they cached whenever the entity is re-created on
    /// their side (a respawn or a dimension change re-creates the local player, and a
    /// spawn packet resets the entity for everyone else), so the values have to be pushed
    /// again even though nothing became dirty on our side.
    pub fn refresh_synced_data(&self) {
        let world = self.world.load();
        let version = CURRENT_MC_VERSION;
        if let Some(buf) = self
            .synched_data
            .get_non_default_values_for_version(&version)
        {
            let packet = CSetEntityMetadata::new(self.entity_id.into(), buf);
            self.send_java_metadata_packet(&world, &packet);
        }
        self.synched_data.clear_dirty();
    }

    pub fn set_pose(&self, pose: EntityPose) {
        if self.pose.load() == pose {
            return;
        }

        self.world.load().plugin_event(|| {
            crate::plugin::api::events::entity::entity_pose_change::EntityPoseChangeEvent {
                entity_id: self.entity_id,
                pose: pose as u32,
            }
        });

        self.pose.store(pose);
        let pose = pose as i32;
        let mut bedrock_meta = SyncedActorDataList::new();
        bedrock_meta.set(entity_data_key::POSE_INDEX, MetadataValue::Int(pose));
        self.refresh_dimensions_into(&mut bedrock_meta);
        self.set_synced_data(tracked_data::entity::DATA_POSE, VarInt(pose));
        self.send_bedrock_actor_data(&bedrock_meta);
    }

    /// Vanilla `getDefaultDimensions` changed, e.g. a baby growing up.
    pub fn set_default_dimensions(&self, dimensions: EntityDimensions) {
        self.default_dimensions.store(Some(dimensions));
        self.refresh_dimensions();
    }

    /// Vanilla `LivingEntity.getHitbox`: the bounding box, with the bottom clipped
    /// to the vehicle seat when riding.
    #[must_use]
    pub fn get_hitbox(&self) -> BoundingBox {
        let aabb = self.bounding_box.load();
        let Some(vehicle) = self.get_vehicle() else {
            return aabb;
        };
        vehicle
            .passenger_riding_position(self)
            .map_or(aabb, |seat| aabb.with_min_y(seat.y.max(aabb.min.y)))
    }

    /// Vanilla `refreshDimensions`: size and bounding box for the current pose.
    pub fn refresh_dimensions(&self) {
        let mut metadata = SyncedActorDataList::new();
        self.refresh_dimensions_into(&mut metadata);
        self.send_bedrock_actor_data(&metadata);
    }

    fn refresh_dimensions_into(&self, metadata: &mut SyncedActorDataList) {
        let dimensions = self.get_dimensions(self.pose.load());
        let old = self.entity_dimension.swap(dimensions);
        // Vanilla `reapplyPosition`: the box is rebuilt even at the same size
        self.bounding_box.store(Self::make_bounding_box(
            self.entity_type,
            self.pos.load(),
            &dimensions,
        ));
        metadata.set(
            entity_data_key::WIDTH,
            MetadataValue::Float(dimensions.width),
        );
        metadata.set(
            entity_data_key::HEIGHT,
            MetadataValue::Float(dimensions.height),
        );
        if !self.first_tick.load(Ordering::Relaxed)
            && !self.no_physics.load(Ordering::Relaxed)
            && dimensions.width <= 4.0
            && dimensions.height <= 4.0
            && (dimensions.width > old.width || dimensions.height > old.height)
            && self.entity_type != &EntityType::PLAYER
        {
            self.fudge_position_after_size_change(old);
        }
    }

    /// Vanilla `fudgePositionAfterSizeChange`: a grown entity moves to the closest free spot.
    pub fn fudge_position_after_size_change(&self, previous: EntityDimensions) -> bool {
        // The full entity, so block collisions see its context (powder snow, ...)
        let Some(this) = self.world.load().get_entity_by_id(self.entity_id) else {
            return false;
        };
        self.fudge_position_after_size_change_of(this.as_ref(), previous)
    }

    /// `fudge_position_after_size_change` for a caller that already holds the full entity.
    pub fn fudge_position_after_size_change_of(
        &self,
        this: &dyn EntityBase,
        previous: EntityDimensions,
    ) -> bool {
        let world = self.world.load();
        let new = self.get_dimensions(self.pose.load());
        let previous_height = f64::from(previous.height);
        let (new_width, new_height) = (f64::from(new.width), f64::from(new.height));
        let old_center = self.pos.load().add_raw(0.0, previous_height / 2.0, 0.0);
        let width_delta = f64::from((new.width - previous.width).max(0.0)) + 1.0E-6;
        let height_delta = f64::from((new.height - previous.height).max(0.0)) + 1.0E-6;
        if let Some(free) = world.find_free_position(
            this,
            &BoundingBox::of_size(old_center, width_delta, height_delta, width_delta),
            old_center,
            Vector3::new(new_width, new_height, new_width),
        ) {
            self.set_pos(free.add_raw(0.0, -new_height / 2.0, 0.0));
            return true;
        }
        // Grown both ways: free space for the new width at the old height
        if new.width > previous.width
            && new.height > previous.height
            && let Some(free) = world.find_free_position(
                this,
                &BoundingBox::of_size(old_center, width_delta, 1.0E-6, width_delta),
                old_center,
                Vector3::new(new_width, previous_height, new_width),
            )
        {
            self.set_pos(free.add_raw(0.0, -previous_height / 2.0 + 1.0E-6, 0.0));
            return true;
        }
        false
    }

    /// Vanilla `Entity.fireImmune`: the entity type.
    pub fn is_fire_immune(&self) -> bool {
        self.entity_type.fire_immune || self.fire_immune.load(Ordering::Relaxed)
    }

    /// Vanilla `Entity.isInvulnerableToBase`. Driven by the damage type tags, so datapacks
    /// decide what bypasses invulnerability or counts as fire and fall damage.
    /// `cause` is the attacker (vanilla `DamageSource.getEntity`).
    pub fn is_invulnerable_to(
        &self,
        damage_type: &DamageType,
        cause: Option<&dyn EntityBase>,
    ) -> bool {
        let bypasses = damage_type.has_tag(&tag::DamageType::MINECRAFT_BYPASSES_INVULNERABILITY);
        let creative_cause = cause
            .and_then(EntityBase::get_player)
            .is_some_and(Player::is_creative);

        self.removed.load(Ordering::SeqCst)
            || (self.invulnerable.load(Ordering::Relaxed) && !bypasses && !creative_cause)
            || (damage_type.has_tag(&tag::DamageType::MINECRAFT_IS_FIRE) && self.is_fire_immune())
            || (damage_type.has_tag(&tag::DamageType::MINECRAFT_IS_FALL)
                && self
                    .entity_type
                    .has_tag(&tag::EntityType::MINECRAFT_FALL_DAMAGE_IMMUNE))
            // Plugin immunities, which never block damage that bypasses invulnerability.
            || (!bypasses
                && self
                    .damage_immunities
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .contains(damage_type))
    }

    /// Sets if the entity is invulnerable to a specific damage type
    pub fn set_damage_immunity(&self, damage_type: DamageType, immune: bool) {
        let mut immunities = self
            .damage_immunities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if immune {
            if !immunities.contains(&damage_type) {
                immunities.push(damage_type);
            }
        } else {
            // retain is cleaner than finding index and removing
            immunities.retain(|dt| dt != &damage_type);
        }
    }

    /// Sets if the entity is invulnerable to all damage types (except `GENERIC_KILL` and `OUT_OF_WORLD`)
    pub fn set_invulnerable(&self, invulnerable: bool) {
        self.invulnerable.store(invulnerable, Relaxed);
    }

    pub fn check_block_collision(entity: &dyn EntityBase, server: &Server) {
        let aabb = entity.get_entity().bounding_box.load();
        let blockpos = BlockPos::new(
            (aabb.min.x + 0.001).floor() as i32,
            (aabb.min.y + 0.001).floor() as i32,
            (aabb.min.z + 0.001).floor() as i32,
        );
        let blockpos1 = BlockPos::new(
            (aabb.max.x - 0.001).floor() as i32,
            (aabb.max.y - 0.001).floor() as i32,
            (aabb.max.z - 0.001).floor() as i32,
        );
        let world = entity.get_entity().world.load();

        for x in blockpos.0.x..=blockpos1.0.x {
            for y in blockpos.0.y..=blockpos1.0.y {
                for z in blockpos.0.z..=blockpos1.0.z {
                    let pos = BlockPos::new(x, y, z);
                    let (block, state) = world.get_block_and_state(&pos);
                    let block_outlines = state.get_block_outline_shapes_at(&pos);

                    if state.outline_shapes.is_empty() {
                        world
                            .block_registry
                            .on_entity_collision(block, &world, entity, &pos, state, server);
                        let fluid = world.get_fluid(&pos);
                        world
                            .block_registry
                            .on_entity_collision_fluid(fluid, &pos, entity);
                        continue;
                    }
                    for outline in block_outlines {
                        let outline_aabb = outline.at_pos(pos);
                        if outline_aabb.intersects(&aabb) {
                            world
                                .block_registry
                                .on_entity_collision(block, &world, entity, &pos, state, server);
                            let fluid = world.get_fluid(&pos);
                            world
                                .block_registry
                                .on_entity_collision_fluid(fluid, &pos, entity);
                            break;
                        }
                    }
                }
            }
        }
    }

    /// Vanilla `Entity.teleportCrossDimension`: a copy of the entity goes on in the other world, with
    /// the riders that are not players.
    pub fn change_world(
        &self,
        position: Vector3<f64>,
        yaw: Option<f32>,
        pitch: Option<f32>,
        world: &Arc<World>,
    ) {
        // S12: a world unloaded in region mode saved its entities already.
        if world.is_retired() {
            return;
        }
        let old_world = self.world.load_full();
        let Some(entity) = old_world.get_entity_by_id(self.entity_id) else {
            return;
        };
        let riders = r#type::self_and_passengers(&entity);
        for rider in &riders {
            rider.get_entity().drop_leash_silent();
        }
        let mut nbt = NbtCompound::new();
        entity.write_nbt(&mut nbt);
        if !old_world.discard_entity_for(entity.as_ref(), RemovalReason::ChangedDimension) {
            return;
        }
        for rider in riders.iter().skip(1) {
            if rider.get_player().is_none() {
                old_world.discard_entity(rider.as_ref());
            }
        }

        let copy = r#type::load_entity(self.entity_type, position, &nbt, world);
        if let Some(yaw) = yaw {
            copy.get_entity().set_rotation(yaw, self.pitch.load());
        }
        if let Some(pitch) = pitch {
            copy.get_entity().set_pitch(pitch);
        }
        for moved in r#type::self_and_passengers(&copy) {
            moved.get_entity().set_pos(position);
            match moved.get_mob() {
                Some(mob) => mob.mob_init_data_tracker(),
                None => moved.init_data_tracker(),
            }
            world.add_entity_silent(moved);
        }
    }

    pub fn teleport(
        &self,
        position: Vector3<f64>,
        yaw: Option<f32>,
        pitch: Option<f32>,
        world: &World,
    ) {
        // Update server-side position and bounding box
        self.set_pos(position);
        crate::entity::ai::brain::sensing::shared_queries::note_jump(self);
        if let Some(yaw) = yaw {
            self.yaw.store(yaw);
            self.head_yaw.store(yaw);
        }
        if let Some(pitch) = pitch {
            self.set_pitch(pitch);
        }
        // Update cache so we don't send rubberbanding deltas
        self.last_sent_pos.store(position);
        // TODO: use `pumpkin_util::math::pack_degrees`.
        if let Some(yaw) = yaw {
            self.last_sent_yaw
                .store((yaw * 256.0 / 360.0).rem_euclid(256.0) as u8, Relaxed);
        }
        if let Some(pitch) = pitch {
            self.last_sent_pitch
                .store((pitch * 256.0 / 360.0).rem_euclid(256.0) as u8, Relaxed);
        }
        let chunk_pos = self.chunk_pos.load();
        world.broadcast_to_chunk(
            chunk_pos,
            &CEntityPositionSync::new(
                self.entity_id.into(),
                position,
                self.velocity.load(),
                yaw.unwrap_or(self.yaw.load()),
                pitch.unwrap_or(self.pitch.load()),
                self.on_ground.load(Ordering::SeqCst),
            ),
        );
    }

    pub fn get_eye_pos(&self) -> Vector3<f64> {
        let pos = self.pos.load();
        Vector3::new(pos.x, pos.y + self.get_eye_height(), pos.z)
    }

    /// No visual-blocking block between the two eye positions (matching vanilla `ClipContext.Block.VISUAL`).
    #[must_use]
    pub fn has_line_of_sight(&self, other: &Self) -> bool {
        let from = self.get_eye_pos();
        let to = other.get_eye_pos();
        let distance_sq = from.squared_distance_to_vec(&to);
        if distance_sq.is_nan() || distance_sq > 128.0 * 128.0 {
            return false;
        }
        self.world
            .load_full()
            .clip(&pumpkin_world::clip::ClipContext::new(
                from,
                to,
                pumpkin_world::clip::ClipBlock::Visual,
                pumpkin_world::clip::ClipFluid::None,
            ))
            .is_miss
    }

    pub fn get_eye_y(&self) -> f64 {
        self.pos.load().y + f64::from(self.entity_dimension.load().eye_height)
    }

    pub fn is_removed(&self) -> bool {
        self.removal_reason.load().is_some()
    }

    /// Whether it splits when it dies.
    pub fn is_cube(&self) -> bool {
        [
            &EntityType::SLIME,
            &EntityType::MAGMA_CUBE,
            &EntityType::SULFUR_CUBE,
        ]
        .contains(&self.entity_type)
    }

    pub fn is_alive(&self) -> bool {
        !self.is_removed()
    }

    #[must_use]
    pub fn is_affected_by_blocks(&self) -> bool {
        !self.is_removed()
            && (!self.no_physics.load(Ordering::Relaxed) || self.entity_type == &EntityType::VEX)
    }

    #[must_use]
    pub fn is_in_wall(&self) -> bool {
        if self.no_physics.load(Ordering::Relaxed) {
            return false;
        }

        let eye_pos = self.get_eye_pos();
        let half_width = (f64::from(self.entity_dimension.load().width) * 0.8) / 2.0;
        let eye_bb = BoundingBox::new(
            Vector3::new(eye_pos.x - half_width, eye_pos.y, eye_pos.z - half_width),
            Vector3::new(
                eye_pos.x + half_width,
                eye_pos.y + 1.0e-6,
                eye_pos.z + half_width,
            ),
        );
        let min = eye_bb.min_block_pos();
        let max = eye_bb.max_block_pos();
        let world = self.world.load();

        for pos in BlockPos::iterate(min, max) {
            let (block, state) = world.get_block_and_state(&pos);
            if state.is_air() {
                continue;
            }

            if blocks_movement(state, block.id) && state.is_full_cube() {
                return true;
            }
        }

        false
    }

    pub const LEASH_SNAP_DISTANCE: f64 = 12.0;
    pub const LEASH_ELASTIC_DISTANCE: f64 = 6.0;

    /// Moves the leash to `holder` only while `expected_holder_id` still holds it. The check and
    /// the swap happen under one lock, so concurrent transfers (players' packets are handled in
    /// parallel) cannot both win. Returns whether the leash moved.
    pub fn leash_to_if_held_by(
        &self,
        expected_holder_id: i32,
        holder: &Arc<dyn EntityBase>,
        player: &Arc<Player>,
        hand: pumpkin_util::Hand,
    ) -> bool {
        let held_by = |leashed_to: &Option<Weak<dyn EntityBase>>| {
            leashed_to
                .as_ref()
                .and_then(Weak::upgrade)
                .is_some_and(|current| current.get_entity().entity_id == expected_holder_id)
        };
        // Cheap check first so the plugin event only fires for entities that will move. Each lock
        // is released before the next call: the event and `attach_leash` may lock it again.
        let held = held_by(
            &self
                .leashed_to
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if !held || !self.fire_leash_event(holder, player, hand) || !self.leave_vehicle_for_leash()
        {
            return false;
        }
        let mut leashed_to = self
            .leashed_to
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !held_by(&leashed_to) {
            return false;
        }
        let old_holder = leashed_to.replace(Arc::downgrade(holder));
        drop(leashed_to);
        self.send_leash_attached(holder);
        if let Some(old_holder) = old_holder.as_ref().and_then(Weak::upgrade) {
            old_holder.notify_leashee_removed();
        }
        true
    }

    pub(crate) fn attach_leash_if_free(&self, holder: &Arc<dyn EntityBase>) -> bool {
        if !self.leave_vehicle_for_leash() {
            return false;
        }
        let mut leashed_to = self
            .leashed_to
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if leashed_to.is_some() {
            return false;
        }
        *leashed_to = Some(Arc::downgrade(holder));
        drop(leashed_to);
        self.send_leash_attached(holder);
        true
    }

    /// Fires `PlayerLeashEntityEvent`. Returns false if a plugin cancelled it.
    pub(crate) fn fire_leash_event(
        &self,
        holder: &Arc<dyn EntityBase>,
        player: &Arc<Player>,
        hand: pumpkin_util::Hand,
    ) -> bool {
        let allowed = !self.world.load().cancelled_by_plugin(|| {
            crate::plugin::api::events::player::player_leash_entity::PlayerLeashEntityEvent {
                player: player.clone(),
                entity_id: self.entity_id,
                holder_id: holder.get_entity().entity_id,
                hand,
                cancelled: false,
            }
        });
        if !allowed {
            self.resend_leash(player);
        }
        allowed
    }

    fn resend_leash(&self, player: &Player) {
        player.try_send_client_packet(&pumpkin_protocol::java::client::play::CSetEntityLink::new(
            self.entity_id,
            self.get_leash_holder()
                .map_or(-1, |holder| holder.get_entity().entity_id),
            true,
        ));
    }

    pub fn attach_leash(&self, holder: &Arc<dyn EntityBase>) -> bool {
        if !self.leave_vehicle_for_leash() {
            return false;
        }
        let old_holder = self
            .leashed_to
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(Arc::downgrade(holder));
        self.send_leash_attached(holder);
        if let Some(old_holder) = old_holder.as_ref().and_then(Weak::upgrade)
            && old_holder.get_entity().entity_id != holder.get_entity().entity_id
        {
            old_holder.notify_leashee_removed();
        }
        true
    }

    fn leave_vehicle_for_leash(&self) -> bool {
        if let Some(vehicle) = self.get_vehicle() {
            vehicle.get_entity().remove_passenger(self.entity_id);
        }
        self.get_vehicle().is_none()
    }

    /// Vanilla `Entity.resetAngularLeashMomentum`.
    pub(crate) fn reset_angular_leash_momentum(&self) {
        self.leash_angular_momentum.store(0.0);
    }

    /// Resets the leash motion and tells clients about the new holder. Call it without holding
    /// `leashed_to`: sending the packet runs plugin handlers that may lock it again.
    fn send_leash_attached(&self, holder: &Arc<dyn EntityBase>) {
        let holder_entity_id = holder.get_entity().entity_id;
        self.reset_angular_leash_momentum();
        *self
            .delayed_leash
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;

        let je_packet = pumpkin_protocol::java::client::play::CSetEntityLink::new(
            self.entity_id,
            holder_entity_id,
            true,
        );
        self.bedrock_flags
            .fetch_or(1i64 << entity_data_flag::LEASHED, Ordering::Relaxed);
        let mut bedrock_meta = SyncedActorDataList::new();
        bedrock_meta.set(
            entity_data_key::LEASH_HOLDER,
            MetadataValue::Int64(i64::from(holder_entity_id)),
        );
        bedrock_meta.set(
            entity_data_key::FLAGS,
            MetadataValue::Int64(self.bedrock_flags.load(Ordering::Relaxed)),
        );
        let be_packet = CSetActorData {
            target_runtime_id: VarULong(self.entity_id as u64),
            actor_data: bedrock_meta,
            synced_properties: PropertySyncData::default(),
            tick: VarULong(0),
        };

        self.leash_release_cancelled.store(false, Ordering::Relaxed);
        self.world.load().broadcast_to_chunk_editioned(
            self.chunk_pos.load(),
            &je_packet,
            &be_packet,
        );
    }

    /// Fires `EntityUnleashEvent` and returns whether the lead drops, `None` if a plugin cancelled.
    fn ask_unleash(&self, reason: &'static str, drop_leash: bool) -> Option<bool> {
        let event = self.world.load().plugin_event(|| {
            crate::plugin::api::events::entity::entity_unleash::EntityUnleashEvent {
                entity_id: self.entity_id,
                reason,
                drop_leash,
                cancelled: false,
            }
        });
        match event {
            Some(event) if event.cancelled => None,
            Some(event) => Some(event.drop_leash),
            None => Some(drop_leash),
        }
    }

    /// Takes the leash off if `holder` still has it.
    fn release_leash(&self, holder: Option<&Arc<dyn EntityBase>>, drop_leash: bool) -> bool {
        let released = holder.map_or_else(
            || self.take_expired_leash(),
            |holder| self.take_leash(Some(holder.get_entity().entity_id)),
        );
        if released && drop_leash {
            self.spawn_at_location(ItemStack::new(1, &pumpkin_data::item::Item::LEAD));
        }
        released
    }

    /// Takes the leash off for `player`, unless a plugin cancels `PlayerUnleashEntityEvent`.
    pub fn unleash_by_player(
        &self,
        player: &Arc<Player>,
        hand: pumpkin_util::Hand,
        drop_leash: bool,
    ) -> bool {
        if !self.has_leash_data() {
            return false;
        }
        let holder = self.get_leash_holder();
        let event = self.world.load().plugin_event(|| {
            crate::plugin::api::events::player::player_unleash_entity::PlayerUnleashEntityEvent {
                player: player.clone(),
                entity_id: self.entity_id,
                hand,
                drop_leash,
                cancelled: false,
            }
        });
        if event.as_ref().is_some_and(|event| event.cancelled) {
            self.resend_leash(player);
            return false;
        }
        self.release_leash(
            holder.as_ref(),
            event.map_or(drop_leash, |event| event.drop_leash),
        )
    }

    fn release_leash_on_tick(
        &self,
        holder: Option<&Arc<dyn EntityBase>>,
        reason: &'static str,
        drop_leash: bool,
    ) {
        if self.leash_release_cancelled.load(Ordering::Relaxed) {
            return;
        }
        if let Some(drop_leash) = self.ask_unleash(reason, drop_leash) {
            self.release_leash(holder, drop_leash);
        } else {
            self.leash_release_cancelled.store(true, Ordering::Relaxed);
        }
    }

    /// Cuts leash connections, returning `None` when there are none to cut.
    /// `Some(false)` means no cut succeeded; callers must not fall through to shearing.
    pub fn shear_off_all_leash_connections(
        &self,
        caller: &(impl EntityBase + ?Sized),
        player: Option<(&Arc<Player>, pumpkin_util::Hand)>,
    ) -> Option<bool> {
        let world = self.world.load();
        let area = BoundingBox::of_size(self.bounding_box.load().get_center(), 32.0, 32.0, 32.0);
        let connections = world
            .get_entities_at_box(&area)
            .into_iter()
            .filter(|entity| {
                entity
                    .get_entity()
                    .get_leash_holder()
                    .is_some_and(|holder| holder.get_entity().entity_id == self.entity_id)
            })
            .collect::<Vec<_>>();
        if self.get_leash_holder().is_none() && connections.is_empty() {
            return None;
        }
        let mut dropped = self.drop_leash_from_shearing(player, None);
        for entity in connections {
            dropped |= entity
                .get_entity()
                .drop_leash_from_shearing(player, Some(self.entity_id));
        }
        let player = player.map(|(player, _)| player);
        if dropped {
            world.emit_game_event_with_context(
                GameEvent::Shear.name(),
                self.pos.load(),
                &crate::world::game_event::GameEventContext {
                    source_entity: player.map(|player| player.as_ref() as &dyn EntityBase),
                },
            );
            world.play_sound(
                Sound::ItemShearsSnip,
                player.map_or_else(|| caller.sound_source(), |player| player.sound_source()),
                &self.block_pos.load().to_centered_f64(),
            );
        }
        Some(dropped)
    }

    fn drop_leash_from_shearing(
        &self,
        player: Option<(&Arc<Player>, pumpkin_util::Hand)>,
        held_by: Option<i32>,
    ) -> bool {
        let Some(holder) = self.get_leash_holder() else {
            return false;
        };
        if held_by.is_some_and(|holder_id| holder.get_entity().entity_id != holder_id) {
            return false;
        }
        player.map_or_else(
            || self.release_leash(Some(&holder), true),
            |(player, hand)| self.unleash_by_player(player, hand, true),
        )
    }

    /// Removes the leash, returning whether this call took the connection.
    pub fn remove_leash(&self) -> bool {
        self.take_leash(None)
    }

    fn take_leash(&self, held_by: Option<i32>) -> bool {
        let mut leashed_to = self
            .leashed_to
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(holder_id) = held_by
            && leashed_to
                .as_ref()
                .and_then(Weak::upgrade)
                .is_none_or(|holder| holder.get_entity().entity_id != holder_id)
        {
            return false;
        }
        let old_holder = leashed_to.take();
        drop(leashed_to);
        if let Some(old_holder) = &old_holder {
            self.send_leash_removed();
            self.leash_release_cancelled.store(false, Ordering::Relaxed);
            if let Some(holder) = old_holder.upgrade() {
                holder.notify_leashee_removed();
            }
        }
        old_holder.is_some()
    }

    pub fn drop_leash(&self) -> bool {
        self.drop_leash_for("UNKNOWN")
    }

    /// Takes the leash off and drops the lead, unless plugins object. `reason` is a name of
    /// Bukkit's `UnleashReason`.
    pub fn drop_leash_for(&self, reason: &'static str) -> bool {
        if !self.has_leash_data() {
            return false;
        }
        let holder = self.get_leash_holder();
        self.ask_unleash(reason, true)
            .is_some_and(|drop_leash| self.release_leash(holder.as_ref(), drop_leash))
    }

    /// Vanilla `Leashable.dropLeash`, which does not ask plugins.
    fn drop_leash_silent(&self) {
        if let Some(holder) = self.get_leash_holder()
            && self.take_leash(Some(holder.get_entity().entity_id))
        {
            self.spawn_at_location(ItemStack::new(1, &pumpkin_data::item::Item::LEAD));
        }
    }

    fn take_expired_leash(&self) -> bool {
        let mut leashed_to = self
            .leashed_to
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if leashed_to
            .as_ref()
            .is_none_or(|holder| holder.strong_count() > 0)
        {
            return false;
        }
        *leashed_to = None;
        drop(leashed_to);
        self.send_leash_removed();
        self.leash_release_cancelled.store(false, Ordering::Relaxed);
        true
    }

    pub fn has_leash_data(&self) -> bool {
        self.leashed_to
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// Vanilla `Leashable.leashableLeashedTo`: entities in the 32 block box around this one
    /// that are leashed to it.
    pub fn leashable_leashed_to(&self) -> Vec<Arc<dyn EntityBase>> {
        leashable_in_area(
            &self.world.load(),
            self.bounding_box.load().get_center(),
            self.entity_id,
        )
    }

    pub fn drop_all_leash_connections(
        &self,
        player: &Arc<Player>,
        hand: pumpkin_util::Hand,
    ) -> bool {
        let world = self.world.load();
        let mut dropped = self.unleash_by_player(player, hand, true);
        for other in self.leashable_leashed_to() {
            let other = other.get_entity();
            // Another player may have moved this leash since the scan.
            let still_held = other
                .get_leash_holder()
                .is_some_and(|holder| holder.get_entity().entity_id == self.entity_id);
            if still_held && other.unleash_by_player(player, hand, true) {
                dropped = true;
            }
        }

        if dropped {
            // Paper Entity.dropAllLeashConnections (Entity.java:3185-3202) never removes a knot
            // itself: the knot goes (DROP) only through notifyLeasheeRemoved once no leash is
            // left on it (LeashFenceKnotEntity.java:118-121), which `take_leash` calls.
            world.emit_game_event(
                pumpkin_data::game_event::GameEvent::Shear.name(),
                self.pos.load(),
            );
        }
        dropped
    }

    fn send_leash_removed(&self) {
        let je_packet =
            pumpkin_protocol::java::client::play::CSetEntityLink::new(self.entity_id, -1, true);
        self.bedrock_flags
            .fetch_and(!(1i64 << entity_data_flag::LEASHED), Ordering::Relaxed);
        let mut bedrock_meta = SyncedActorDataList::new();
        bedrock_meta.set(entity_data_key::LEASH_HOLDER, MetadataValue::Int64(-1));
        bedrock_meta.set(
            entity_data_key::FLAGS,
            MetadataValue::Int64(self.bedrock_flags.load(Ordering::Relaxed)),
        );
        let be_packet = CSetActorData {
            target_runtime_id: VarULong(self.entity_id as u64),
            actor_data: bedrock_meta,
            synced_properties: PropertySyncData::default(),
            tick: VarULong(0),
        };

        self.world.load().broadcast_to_chunk_editioned(
            self.chunk_pos.load(),
            &je_packet,
            &be_packet,
        );
    }

    pub fn write_leash_data(&self, nbt: &mut NbtCompound) {
        let holder = self.get_leash_holder();
        let leash = match holder {
            Some(holder) if holder.get_entity().entity_type == &EntityType::LEASH_KNOT => {
                Some(DelayedLeash::Knot(holder.get_entity().block_pos.load()))
            }
            Some(holder) => Some(DelayedLeash::Entity(holder.get_entity().entity_uuid)),
            None => *self
                .delayed_leash
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        };
        match leash {
            Some(DelayedLeash::Entity(uuid)) => {
                let mut tag = NbtCompound::new();
                tag.put_uuid("UUID", uuid);
                nbt.put_compound("leash", tag);
            }
            Some(DelayedLeash::Knot(pos)) => nbt.put("leash", block_pos_to_tag(pos)),
            None => {}
        }
    }

    pub fn read_leash_data(&self, nbt: &NbtCompound) {
        let leash = match nbt.get("leash") {
            Some(NbtTag::Compound(tag)) => tag.get_uuid("UUID").map(DelayedLeash::Entity),
            Some(pos @ NbtTag::IntArray(_)) => block_pos_from_tag(pos).map(DelayedLeash::Knot),
            _ => None,
        };
        if leash.is_none() {
            self.remove_leash();
        }
        *self
            .leashed_to
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *self
            .delayed_leash
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = leash;
    }

    fn restore_leash_from_save(&self, delayed: DelayedLeash) {
        let world = self.world.load();
        let holder = match delayed {
            DelayedLeash::Entity(uuid) => world.get_entity_by_uuid(uuid).or_else(|| {
                world
                    .get_player_by_uuid(uuid)
                    .map(|p| p as Arc<dyn EntityBase>)
            }),
            DelayedLeash::Knot(pos) => Some(LeashKnotEntity::get_or_create(&world, pos)),
        };
        if let Some(holder) = holder {
            self.attach_leash(&holder);
        } else if self.tick_count.load(Relaxed) > LEASH_RESTORE_TIMEOUT {
            self.spawn_at_location(ItemStack::new(1, &pumpkin_data::item::Item::LEAD));
            *self
                .delayed_leash
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
    }

    /// Applies leash snapping and the elastic pull. Mobs handle the other outcomes.
    pub fn tick_leash(&self, caller: &dyn EntityBase) -> LeashTick {
        let delayed = *self
            .delayed_leash
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(delayed) = delayed {
            self.restore_leash_from_save(delayed);
        }

        let holder = {
            let Ok(guard) = self.leashed_to.try_lock() else {
                return LeashTick::NotLeashed;
            };
            let Some(holder) = guard.as_ref() else {
                return LeashTick::NotLeashed;
            };
            holder.upgrade()
        };

        let world = self.world.load();
        let stale_holder = holder.clone();
        let Some(holder) = holder
            .filter(|holder| caller.can_interact_with_level() && holder.can_interact_with_level())
        else {
            self.release_leash_on_tick(
                stale_holder.as_ref(),
                if caller.get_entity().is_alive() {
                    "HOLDER_GONE"
                } else {
                    "LEASHED_GONE"
                },
                world.level_info.load().game_rules.entity_drops,
            );
            return LeashTick::NotLeashed;
        };
        let holder_entity = holder.get_entity();
        if !Arc::ptr_eq(&holder_entity.world.load(), &world) {
            return LeashTick::NotLeashed;
        }

        let distance = self.leash_distance_to(holder_entity);
        holder.notify_leash_holder(caller);
        if distance > caller.leash_snap_distance() {
            let holder_pos = holder_entity.pos.load();
            self.world
                .load()
                .play_sound(Sound::ItemLeadBreak, SoundCategory::Neutral, &holder_pos);
            // Vanilla `leashTooFarBehaviour`
            self.drop_leash_for("DISTANCE");
            return LeashTick::Snapped;
        }
        let elastic_threshold = caller.leash_elastic_distance()
            - f64::from(holder_entity.width())
            - f64::from(self.width());
        let result = if distance > elastic_threshold
            && self.check_elastic_interactions(caller, holder.as_ref())
        {
            LeashTick::Elastic(holder)
        } else {
            LeashTick::CloseRange(holder)
        };

        let momentum = self.leash_angular_momentum.load();
        self.yaw.store(self.yaw.load() - momentum as f32);
        self.leash_angular_momentum
            .store(momentum * f64::from(self.leash_angular_friction()));
        result
    }

    /// Pulls the entity back with a damped spring on each attachment point beyond the slack.
    fn check_elastic_interactions(&self, caller: &dyn EntityBase, holder: &dyn EntityBase) -> bool {
        let quad_connection = holder.support_quad_leash_as_holder() && caller.support_quad_leash();
        let slack_distance = caller.leash_elastic_distance();
        let (entity_points, holder_points): (&[Vector3<f64>], &[Vector3<f64>]) = if quad_connection
        {
            (
                &SHARED_QUAD_ATTACHMENT_POINTS,
                &SHARED_QUAD_ATTACHMENT_POINTS,
            )
        } else {
            (&[ENTITY_ATTACHMENT_POINT], &[LEASHER_ATTACHMENT_POINT])
        };

        let holder_entity = holder.get_entity();
        let entity_movement = holder_movement(caller);
        let entity_dimensions = Vector3::new(
            f64::from(self.width()),
            f64::from(self.height()),
            f64::from(self.width()),
        );
        let holder_dimensions = Vector3::new(
            f64::from(holder_entity.width()),
            f64::from(holder_entity.height()),
            f64::from(holder_entity.width()),
        );
        let entity_yaw = self.yaw.load().to_radians();
        let holder_yaw = holder_entity.yaw.load().to_radians();
        let entity_pos = self.pos.load();
        let holder_pos = holder_entity.pos.load();

        let mut force = Vector3::new(0.0, 0.0, 0.0);
        let mut torque = 0.0;
        let mut pulled = false;
        for (entity_point, holder_point) in entity_points.iter().zip(holder_points) {
            let lever_arm = y_rot(
                entity_point.multiply(
                    entity_dimensions.x,
                    entity_dimensions.y,
                    entity_dimensions.z,
                ),
                -entity_yaw,
            );
            let entity_attach = entity_pos + lever_arm;
            let holder_attach = holder_pos
                + y_rot(
                    holder_point.multiply(
                        holder_dimensions.x,
                        holder_dimensions.y,
                        holder_dimensions.z,
                    ),
                    -holder_yaw,
                );
            let attach_distance = (holder_attach - entity_attach).length();
            if attach_distance < slack_distance {
                continue;
            }
            let mut displacement =
                (holder_attach - entity_attach).normalize() * (attach_distance - slack_distance);
            torque += lever_arm.z * displacement.x - lever_arm.x * displacement.z;
            if entity_movement.dot(&displacement) >= 0.0 {
                displacement = displacement * f64::from(0.3f32);
            }
            force += displacement;
            pulled = true;
        }
        if !pulled {
            return false;
        }

        let scale = if quad_connection { 0.25 } else { 1.0 };
        self.leash_angular_momentum.store(
            self.leash_angular_momentum.load() + LEASH_TORSIONAL_ELASTICITY * torque * scale,
        );
        let relative_velocity = holder_movement(holder) - caller.known_movement();
        let pull = (force * scale).multiply(
            LEASH_AXIS_ELASTICITY.x,
            LEASH_AXIS_ELASTICITY.y,
            LEASH_AXIS_ELASTICITY.z,
        ) + relative_velocity * LEASH_STIFFNESS;
        self.velocity.store(self.velocity.load() + pull);
        self.velocity_dirty.store(true, Relaxed);
        true
    }

    fn leash_angular_friction(&self) -> f32 {
        if self.on_ground.load(Ordering::Relaxed) {
            let below = self.get_block_pos_below_that_affects_my_movement();
            self.world.load().get_block(&below).slipperiness * 0.91
        } else if self.touching_water.load(Ordering::Relaxed)
            || self.touching_lava.load(Ordering::Relaxed)
        {
            0.8
        } else {
            0.91
        }
    }

    /// Vanilla `Entity.checkFallDamage`.
    pub fn check_fall_damage(&self, caller: &dyn EntityBase, y_motion: f64, on_ground: bool) {
        if !self.is_in_water() && y_motion < 0.0 {
            self.fall_distance
                .store(self.fall_distance.load() - f64::from(y_motion as f32));
        }
        if !on_ground {
            return;
        }
        let fall_distance = self.fall_distance.swap(0.0);
        if fall_distance > 0.0 {
            let world = self.world.load_full();
            let block = world.get_block(&self.get_pos_with_y_offset(0.2).0);
            world
                .block_registry
                .on_landed_upon(block, &world, fall_distance, caller);
            self.emit_hit_ground(caller);
        }
    }

    pub(crate) fn emit_hit_ground(&self, caller: &dyn EntityBase) {
        let world = self.world.load();
        let supporting_state = world.get_block_state_id(&self.get_pos_with_y_offset(0.2).0);
        world.emit_game_event_at(
            GameEvent::HitGround,
            self.pos.load(),
            supporting_state,
            Some(caller),
        );
    }

    /// Vanilla `Entity.causeFallDamage`: no damage, only the passengers take the fall.
    pub fn cause_fall_damage(&self, fall_distance: f64, damage_modifier: f32) -> bool {
        if !self
            .entity_type
            .has_tag(&tag::EntityType::MINECRAFT_FALL_DAMAGE_IMMUNE)
        {
            self.propagate_fall_to_passengers(fall_distance, damage_modifier);
        }
        false
    }

    /// Vanilla `propagateFallToPassengers`.
    pub fn propagate_fall_to_passengers(&self, fall_distance: f64, damage_modifier: f32) {
        let passengers = self
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for passenger in passengers {
            passenger.cause_fall_damage(passenger.as_ref(), fall_distance, damage_modifier);
        }
    }

    /// Caps a fall a taut leash has caught.
    pub fn check_fall_distance_accumulation(&self) {
        if self.velocity.load().y > -0.5 && self.fall_distance.load() > 1.0 {
            self.fall_distance.store(1.0);
        }
    }

    fn leash_distance_to(&self, other: &Self) -> f64 {
        let center = |entity: &Self| {
            let bounding_box = entity.bounding_box.load();
            (bounding_box.min + bounding_box.max) * 0.5
        };
        (center(other) - center(self)).length()
    }

    pub fn spawn_at_location(&self, stack: ItemStack) {
        self.spawn_at_location_with_offset(stack, Vector3::default());
    }

    pub fn spawn_at_location_with_offset(&self, stack: ItemStack, offset: Vector3<f64>) {
        if stack.is_empty() {
            return;
        }
        let world = self.world.load();
        let pos = self.pos.load() + offset;
        let entity = Self::new(world.clone(), pos, &EntityType::ITEM);
        let item_entity = ItemEntity::new(entity, stack);
        world.spawn_entity(Arc::new(item_entity));
    }

    pub fn has_passengers(&self) -> bool {
        !self
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    pub fn has_passenger(&self, id: i32) -> bool {
        self.passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|passenger| passenger.get_entity().entity_id == id)
    }

    pub fn has_vehicle(&self) -> bool {
        self.vehicle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|v| v.strong_count() > 0)
    }

    pub fn get_vehicle(&self) -> Option<Arc<dyn EntityBase>> {
        self.vehicle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade)
    }

    /// Whether the entity `entity_id` is this entity's vehicle, or that vehicle's, and so on.
    #[must_use]
    pub fn rides_through(&self, entity_id: i32) -> bool {
        let mut current = self.get_vehicle();
        while let Some(vehicle) = current {
            if vehicle.get_entity().entity_id == entity_id {
                return true;
            }
            current = vehicle.get_entity().get_vehicle();
        }
        false
    }

    /// Vanilla `getRootVehicle`, `None` when not riding.
    pub fn get_root_vehicle(&self) -> Option<Arc<dyn EntityBase>> {
        let mut root = self.get_vehicle()?;
        while let Some(vehicle) = root.get_entity().get_vehicle() {
            root = vehicle;
        }
        Some(root)
    }

    /// Vanilla `isPassengerOfSameVehicle`: same root vehicle, or the same entity.
    #[must_use]
    pub fn is_passenger_of_same_vehicle(&self, other: &Self) -> bool {
        self.root_vehicle_id() == other.root_vehicle_id()
    }

    pub fn is_leashed(&self) -> bool {
        self.leashed_to
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|h| h.strong_count() > 0)
    }

    pub fn get_leash_holder(&self) -> Option<Arc<dyn EntityBase>> {
        self.leashed_to
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade)
    }

    pub fn try_add_passenger(&self, vehicle: Arc<dyn EntityBase>, passenger: Arc<dyn EntityBase>) {
        if vehicle.can_add_passenger(passenger.as_ref()) {
            self.add_passenger(vehicle, passenger);
        }
    }

    pub fn add_passenger(
        &self,
        vehicle: Arc<dyn EntityBase>,
        passenger: Arc<dyn EntityBase>,
    ) -> bool {
        self.add_passenger_with_force(vehicle, passenger, false)
    }

    pub fn add_passenger_forced(
        &self,
        vehicle: Arc<dyn EntityBase>,
        passenger: Arc<dyn EntityBase>,
    ) -> bool {
        self.add_passenger_with_force(vehicle, passenger, true)
    }

    #[expect(
        clippy::needless_pass_by_value,
        clippy::too_many_lines,
        reason = "callers pass owned Arc for vehicle and passenger, handles mount admission, sync, and events"
    )]
    pub fn add_passenger_with_force(
        &self,
        vehicle: Arc<dyn EntityBase>,
        passenger: Arc<dyn EntityBase>,
        force: bool,
    ) -> bool {
        if !force && !vehicle.can_add_passenger(passenger.as_ref()) {
            return false;
        }
        let mount_event = crate::plugin::api::events::entity::entity_mount::EntityMountEvent::new(
            passenger.get_entity().entity_id,
            self.entity_id,
        );
        let vehicle_enter =
            crate::plugin::api::events::vehicle::vehicle_enter::VehicleEnterEvent::new(
                self.entity_id,
                passenger.get_entity().entity_id,
            );
        if let Some(server) = self.world.load().server.upgrade()
            && (server
                .plugin_manager
                .fire_blocking(&server, vehicle_enter)
                .cancelled
                || server
                    .plugin_manager
                    .fire_blocking(&server, mount_event)
                    .cancelled)
        {
            return false;
        }

        let passenger_entity = passenger.get_entity();
        let passenger_id = passenger_entity.entity_id;

        // Detach from previous vehicle if currently riding another entity, matching vanilla startRiding
        if let Some(old_vehicle) = passenger_entity.get_vehicle() {
            if old_vehicle.get_entity().entity_id == self.entity_id {
                return false;
            }
            old_vehicle
                .get_entity()
                .remove_passenger_before_teleport(passenger_id);
            if passenger_entity.get_vehicle().is_some() {
                return false;
            }
        }

        if passenger.get_mob().is_some()
            && passenger_entity.has_leash_data()
            && !passenger_entity.drop_leash()
        {
            return false;
        }
        let mut passengers = self
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if !force
            && (passengers.len() >= vehicle.max_passengers()
                || passengers
                    .iter()
                    .any(|p| p.get_entity().entity_id == passenger_id))
        {
            return false;
        }

        *passenger_entity
            .vehicle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::downgrade(&vehicle));

        if let Some(player) = passenger.get_player() {
            let other_passenger_type = passengers
                .first()
                .map(|p| format!("minecraft:{}", p.get_entity().entity_type.resource_name));
            player.trigger_advancement(
                crate::entity::player::advancement::trigger::AdvancementTrigger::StartedRiding {
                    vehicle_type: Some(format!("minecraft:{}", self.entity_type.resource_name)),
                    passenger_type: other_passenger_type,
                },
            );
        } else {
            for p in passengers.iter() {
                if let Some(player) = p.get_player() {
                    player.trigger_advancement(
                        crate::entity::player::advancement::trigger::AdvancementTrigger::StartedRiding {
                            vehicle_type: Some(format!(
                                "minecraft:{}",
                                self.entity_type.resource_name
                            )),
                            passenger_type: Some(format!(
                                "minecraft:{}",
                                passenger_entity.entity_type.resource_name
                            )),
                        },
                    );
                }
            }
        }

        let passenger_entity_id = passenger_entity.entity_id;
        passenger_entity
            .bedrock_flags
            .fetch_or(1i64 << entity_data_flag::RIDING, Ordering::Relaxed);
        let mut rider_meta = SyncedActorDataList::new();
        rider_meta.set(
            entity_data_key::FLAGS,
            MetadataValue::Int64(passenger_entity.bedrock_flags.load(Ordering::Relaxed)),
        );
        passenger_entity.send_bedrock_actor_data(&rider_meta);

        let is_first_passenger = passengers.is_empty();
        if passenger.get_player().is_some()
            && passengers.first().and_then(|p| p.get_player()).is_none()
        {
            passengers.insert(0, passenger.clone());
        } else {
            passengers.push(passenger.clone());
        }
        let is_controlling = passengers
            .first()
            .is_some_and(|p| p.get_entity().entity_id == passenger_entity_id);
        let link_type = if is_controlling { 1 } else { 2 };

        let passenger_ids: Vec<VarInt> = passengers
            .iter()
            .map(|p| VarInt(p.get_entity().entity_id))
            .collect();
        drop(passengers);

        position_rider(vehicle.as_ref(), passenger.as_ref());

        if let Some(player) = passenger.get_player() {
            let id = player
                .teleport_id_count
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1;
            let seat_pos = passenger_entity.pos.load();
            *player
                .awaiting_teleport
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((id.into(), seat_pos));
            player.try_send_client_packet(&CPlayerPosition::new(
                id.into(),
                seat_pos,
                Vector3::new(0.0, 0.0, 0.0),
                0.0,
                0.0,
                vec![PositionFlag::YRot, PositionFlag::XRot],
            ));
        }

        let be_link = pumpkin_protocol::bedrock::client::CSetActorLink {
            link: pumpkin_protocol::bedrock::client::common::ActorLink {
                ridden_unique_id: VarLong(i64::from(self.entity_id)),
                rider_unique_id: VarLong(i64::from(passenger_entity_id)),
                link_type,
                immediate: true,
                rider_initiated: true,
                vehicle_angular_velocity: 0.0,
            },
        };

        let world = self.world.load();
        let chunk_pos = self.chunk_pos.load();
        world.broadcast_to_chunk_editioned(
            chunk_pos,
            &CSetPassengers::new(VarInt(self.entity_id), &passenger_ids),
            &be_link,
        );

        vehicle.on_passenger_added(passenger.as_ref(), is_first_passenger);
        true
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "callers pass owned Arc for vehicle and passenger"
    )]
    pub fn add_passenger_silently(
        &self,
        vehicle: Arc<dyn EntityBase>,
        passenger: Arc<dyn EntityBase>,
    ) {
        let passenger_entity = passenger.get_entity();
        if let Some(old_vehicle) = passenger_entity.get_vehicle() {
            if old_vehicle.get_entity().entity_id == self.entity_id {
                return;
            }
            old_vehicle
                .get_entity()
                .remove_passenger_sync(passenger_entity.entity_id);
        }
        *passenger_entity
            .vehicle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::downgrade(&vehicle));
        let mut passengers = self
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if passenger.get_player().is_some()
            && passengers.first().and_then(|p| p.get_player()).is_none()
        {
            passengers.insert(0, passenger);
        } else {
            passengers.push(passenger);
        }
        drop(passengers);
    }

    fn write_passengers(&self, nbt: &mut NbtCompound) {
        let passengers = self
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let passengers: Vec<NbtTag> = passengers
            .iter()
            .filter(|passenger| {
                passenger.get_player().is_none() && !passenger.get_entity().is_removed()
            })
            .map(|passenger| {
                let mut tag = NbtCompound::new();
                passenger.write_nbt(&mut tag);
                NbtTag::Compound(tag)
            })
            .collect();
        if !passengers.is_empty() {
            nbt.put_list("Passengers", passengers);
        }
    }

    pub(crate) fn remove_passenger_on_disconnect(&self, passenger_id: i32) {
        let mut passengers = self
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let removed_passenger = passengers
            .iter()
            .position(|passenger| passenger.get_entity().entity_id == passenger_id)
            .map(|index| {
                let passenger = passengers.remove(index);
                *passenger
                    .get_entity()
                    .vehicle
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                passenger
            });
        let is_last_passenger = passengers.is_empty();

        let passenger_ids: Vec<VarInt> = passengers
            .iter()
            .map(|passenger| VarInt(passenger.get_entity().entity_id))
            .collect();
        drop(passengers);

        let be_unlink = pumpkin_protocol::bedrock::client::CSetActorLink {
            link: pumpkin_protocol::bedrock::client::common::ActorLink {
                ridden_unique_id: VarLong(i64::from(self.entity_id)),
                rider_unique_id: VarLong(i64::from(passenger_id)),
                link_type: 0,
                immediate: true,
                rider_initiated: false,
                vehicle_angular_velocity: 0.0,
            },
        };

        self.world.load().broadcast_to_chunk_editioned(
            self.chunk_pos.load(),
            &CSetPassengers::new(VarInt(self.entity_id), &passenger_ids),
            &be_unlink,
        );

        if let Some(passenger) = removed_passenger
            && let Some(this) = self.world.load().get_entity_by_id(self.entity_id)
        {
            this.on_passenger_removed(passenger.as_ref(), is_last_passenger);
        }
    }

    pub fn remove_passenger_sync(&self, passenger_id: i32) {
        self.remove_passenger_on_disconnect(passenger_id);
    }

    pub fn remove_passenger(&self, passenger_id: i32) {
        self.remove_passenger_internal(passenger_id, true);
    }

    pub fn remove_passenger_before_teleport(&self, passenger_id: i32) {
        self.remove_passenger_internal(passenger_id, false);
    }

    #[allow(clippy::too_many_lines)]
    fn remove_passenger_internal(&self, passenger_id: i32, reposition: bool) {
        let dismount_event =
            crate::plugin::api::events::entity::entity_dismount::EntityDismountEvent::new(
                passenger_id,
                self.entity_id,
            );
        let vehicle_exit = crate::plugin::api::events::vehicle::vehicle_exit::VehicleExitEvent::new(
            self.entity_id,
            passenger_id,
        );
        if let Some(server) = self.world.load().server.upgrade()
            && (server
                .plugin_manager
                .fire_blocking(&server, vehicle_exit)
                .cancelled
                || server
                    .plugin_manager
                    .fire_blocking(&server, dismount_event)
                    .cancelled)
        {
            return;
        }

        let (removed_passenger, passenger_ids, is_last_passenger) = {
            let mut passengers = self
                .passengers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let removed_passenger = passengers
                .iter()
                .position(|p| p.get_entity().entity_id == passenger_id)
                .map(|idx| {
                    let passenger = passengers.remove(idx);
                    let vehicle = passenger
                        .get_entity()
                        .vehicle
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    (passenger, vehicle)
                });
            let is_last_passenger = passengers.is_empty();

            let passenger_ids: Vec<VarInt> = passengers
                .iter()
                .map(|p| VarInt(p.get_entity().entity_id))
                .collect();
            (removed_passenger, passenger_ids, is_last_passenger)
        };

        let chunk_pos = self.chunk_pos.load();

        if let Some((passenger, vehicle)) = removed_passenger {
            if let Some(this) = self.world.load().get_entity_by_id(self.entity_id) {
                this.on_passenger_removed(passenger.as_ref(), is_last_passenger);
            }
            let vehicle_box = self.bounding_box.load();
            let passenger_entity = passenger.get_entity();

            // Pre-allocate teleport ID and block movement packets BEFORE sending
            // CSetPassengers. This prevents a race condition where the client receives
            // the dismount packet, sends stale position packets from the old riding
            // position, and the server processes them before the teleport arrives.
            let teleport_id = if reposition && let Some(player) = passenger.get_player() {
                let id = player
                    .teleport_id_count
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    + 1;
                // Use fallback position as placeholder — updated below with real position
                let placeholder =
                    Vector3::new(self.pos.load().x, vehicle_box.max.y, self.pos.load().z);
                *player
                    .awaiting_teleport
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some((id.into(), placeholder));
                Some(id)
            } else {
                None
            };

            // Vanilla: ridingCooldown = 60 (prevents immediate re-mount)
            passenger_entity.riding_cooldown.store(60, Relaxed);
            // TODO: world.emitGameEvent(passenger, GameEvent.ENTITY_DISMOUNT, vehicle.pos)

            passenger_entity
                .bedrock_flags
                .fetch_and(!(1i64 << entity_data_flag::RIDING), Ordering::Relaxed);
            let mut rider_meta = SyncedActorDataList::new();
            rider_meta.set(
                entity_data_key::FLAGS,
                MetadataValue::Int64(passenger_entity.bedrock_flags.load(Ordering::Relaxed)),
            );
            passenger_entity.send_bedrock_actor_data(&rider_meta);

            // Send CSetPassengers directly to the dismounting player before broadcasting it.
            let world = self.world.load();
            let passengers_packet = CSetPassengers::new(VarInt(self.entity_id), &passenger_ids);
            let be_unlink = pumpkin_protocol::bedrock::client::CSetActorLink {
                link: pumpkin_protocol::bedrock::client::common::ActorLink {
                    ridden_unique_id: VarLong(i64::from(self.entity_id)),
                    rider_unique_id: VarLong(i64::from(passenger_id)),
                    link_type: 0,
                    immediate: true,
                    rider_initiated: false,
                    vehicle_angular_velocity: 0.0,
                },
            };
            if let Some(player) = passenger.get_player() {
                player.try_enqueue_packet_editioned(&passengers_packet, &be_unlink);
                world.broadcast_to_chunk_except_editioned(
                    chunk_pos,
                    &[player.get_entity().entity_uuid],
                    &passengers_packet,
                    &be_unlink,
                );
            } else {
                world.broadcast_to_chunk_editioned(chunk_pos, &passengers_packet, &be_unlink);
            }

            if !reposition {
                return;
            }

            // Vanilla `LivingEntity.dismountVehicle`; other passengers stay where they are.
            if passenger.get_living_entity().is_none() {
                return;
            }
            let dismount_pos =
                self.dismount_target(vehicle.and_then(|vehicle| vehicle.upgrade()), &passenger);
            let dismount_pos = passenger.get_player().map_or(dismount_pos, |player| {
                player.dismount_destination(dismount_pos)
            });

            // Clean up any remaining reference to the dismounted passenger.
            passenger_entity.set_pos(dismount_pos);

            // Phase 2: Teleport to safety (unblocks movement)
            if let Some(player) = passenger.get_player() {
                if let Some(id) = teleport_id {
                    player.get_entity().set_pos(dismount_pos);
                    // Update awaiting_teleport with the real dismount position
                    *player
                        .awaiting_teleport
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        Some((id.into(), dismount_pos));
                    // Use send_client_packet so the teleport goes through
                    // the same packet queue as CSetPassengers, preserving send order.
                    // Vanilla uses DELTA | ROT flags: position absolute, delta/rotation relative.
                    // With rotation relative and yaw/pitch=0, the client preserves its current look.
                    player.try_send_client_packet(&CPlayerPosition::new(
                        id.into(),
                        dismount_pos,
                        Vector3::new(0.0, 0.0, 0.0),
                        0.0,
                        0.0,
                        vec![
                            PositionFlag::DeltaX,
                            PositionFlag::DeltaY,
                            PositionFlag::DeltaZ,
                            PositionFlag::YRot,
                            PositionFlag::XRot,
                        ],
                    ));
                    if let Some(client) = player.client.bedrock() {
                        player.send_bedrock_teleport(client);
                    }
                }

                // Vanilla: setSneaking(false) after dismount via sneak input
                if passenger_entity.sneaking.load(Relaxed) {
                    passenger_entity.set_sneaking(false);
                }
            } else {
                passenger_entity.set_pos(dismount_pos);
            }
        } else {
            // No passenger was removed, still need to broadcast the passenger list
            let world = self.world.load();
            world.broadcast_to_chunk(
                chunk_pos,
                &CSetPassengers::new(VarInt(self.entity_id), &passenger_ids),
            );
        }
    }

    /// Vanilla `LivingEntity.dismountVehicle`: the vehicle's spot for the passenger, or a free
    /// one near it when the vehicle is gone or inside a portal.
    fn dismount_target(
        &self,
        vehicle: Option<Arc<dyn EntityBase>>,
        passenger: &Arc<dyn EntityBase>,
    ) -> Vector3<f64> {
        let rider = passenger.get_entity();
        if rider.is_removed() {
            return rider.pos.load();
        }
        let world = self.world.load();
        if let Some(vehicle) = vehicle
            && !self.is_removed()
            && !world
                .get_block(&self.block_pos.load())
                .has_tag(&tag::Block::MINECRAFT_PORTALS)
        {
            return vehicle.dismount_location_for_passenger(passenger.as_ref());
        }
        let pos = rider.pos.load();
        let target = Vector3::new(pos.x, pos.y.max(self.pos.load().y), pos.z);
        let (width, height) = (f64::from(rider.width()), f64::from(rider.height()));
        if width > 4.0 || height > 4.0 {
            return target;
        }
        let half_height = height / 2.0;
        let center = target.add_raw(0.0, half_height, 0.0);
        let size = Vector3::new(width, height, width);
        // `AABB.ofSize`
        let allowed_centers = BoundingBox::new(center - size * 0.5, center + size * 0.5);
        world
            .find_free_position(passenger.as_ref(), &allowed_centers, center, size)
            .map_or(target, |free| free.add_raw(0.0, -half_height, 0.0))
    }

    pub fn check_out_of_world(&self, dyn_self: &dyn EntityBase) {
        if self.pos.load().y < f64::from(self.world.load().dimension.min_y) - 64.0 {
            dyn_self.tick_in_void(dyn_self);
        }
    }

    pub fn reset_state(&self) {
        self.pose.store(EntityPose::Standing);
        self.refresh_dimensions();
        // Through the flag too, or both editions keep showing the glide after respawn
        if self.is_fall_flying() {
            self.set_fall_flying(false);
        }
        self.extinguish();
        self.set_on_fire(false);
    }

    pub fn slow_movement(&self, state: &BlockState, multiplier: Vector3<f64>) {
        match self.entity_type.id {
            v if v == EntityType::PLAYER.id => {
                if let Some(player_entity) = self.get_player()
                    && player_entity.is_flying()
                {
                    return;
                }
            }
            v if (v == EntityType::SPIDER.id || v == EntityType::CAVE_SPIDER.id)
                && Block::from_state_id(state.id).id == Block::COBWEB.id =>
            {
                return;
            }
            v if v == EntityType::WITHER.id => {
                return;
            }
            _ => {}
        }
        self.fall_distance.store(0.0);
        self.movement_multiplier.store(multiplier);
    }

    pub fn set_custom_data(&self, namespace: &str, key: &str, value: NbtTag) {
        let mut custom_data = self
            .custom_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut namespace_data = custom_data
            .child_tags
            .remove(namespace)
            .and_then(|tag| match tag {
                NbtTag::Compound(compound) => Some(compound),
                _ => None,
            })
            .unwrap_or_default();

        namespace_data.child_tags.insert(key.into(), value);
        custom_data
            .child_tags
            .insert(namespace.into(), NbtTag::Compound(namespace_data));
    }

    pub fn get_custom_data(&self, namespace: &str, key: &str) -> Option<NbtTag> {
        let custom_data = self
            .custom_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        custom_data
            .get(namespace)?
            .extract_compound()?
            .get(key)
            .cloned()
    }

    pub fn remove_custom_data(&self, namespace: &str, key: &str) {
        let mut custom_data = self
            .custom_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let Some(NbtTag::Compound(mut namespace_data)) = custom_data.child_tags.remove(namespace)
        else {
            return;
        };

        namespace_data.child_tags.remove(key);
        if !namespace_data.is_empty() {
            custom_data
                .child_tags
                .insert(namespace.into(), NbtTag::Compound(namespace_data));
        }
    }

    pub fn has_custom_data(&self, namespace: &str, key: &str) -> bool {
        self.get_custom_data(namespace, key).is_some()
    }
}

/// Writes a text component as vanilla `ComponentSerialization.CODEC`.
pub(crate) fn component_to_nbt(component: &TextComponent) -> NbtTag {
    let tag =
        component.to_nbt_tag_for_version(&pumpkin_util::version::JavaMinecraftVersion::V_26_3);
    // A literal string starting with '{' would read back as legacy JSON, so keep it a compound.
    if let NbtTag::String(text) = &tag
        && text.starts_with('{')
    {
        let mut literal = NbtCompound::new();
        literal.put_string("text", text.to_string());
        return NbtTag::Compound(literal);
    }
    tag
}

/// Vanilla stores a text component tag; a string is literal text. Older Pumpkin saves hold a JSON
/// string (same data version, so it can't be told apart by version); [`component_to_nbt`] never
/// emits a literal starting with '{'.
pub(crate) fn component_from_nbt(tag: &NbtTag) -> TextComponent {
    match tag {
        NbtTag::String(json) if json.starts_with('{') => pumpkin_util::serde_json::from_str(json)
            .unwrap_or_else(|_| TextComponent::from_nbt(tag)),
        _ => TextComponent::from_nbt(tag),
    }
}

impl Entity {
    pub fn write_nbt(&self, nbt: &mut NbtCompound) {
        let position = self.pos.load();
        nbt.put_string(
            "id",
            format!("minecraft:{}", self.entity_type.resource_name),
        );
        nbt.put_uuid("UUID", self.entity_uuid);
        let (x, z) = self
            .get_vehicle()
            .map_or((position.x, position.z), |vehicle| {
                let vehicle_pos = vehicle.get_entity().pos.load();
                (vehicle_pos.x, vehicle_pos.z)
            });
        nbt.put(
            "Pos",
            NbtTag::List(vec![x.into(), position.y.into(), z.into()]),
        );
        let velocity = self.velocity.load();
        nbt.put(
            "Motion",
            NbtTag::List(vec![
                velocity.x.into(),
                velocity.y.into(),
                velocity.z.into(),
            ]),
        );
        nbt.put(
            "Rotation",
            NbtTag::List(vec![self.yaw.load().into(), self.pitch.load().into()]),
        );
        if self.entity_type != &EntityType::PLAYER {
            nbt.put_short("Air", self.air_supply.load(Relaxed) as i16);
        }
        nbt.put_double("fall_distance", self.fall_distance.load());
        nbt.put_short("Fire", self.fire_ticks.load(Relaxed) as i16);
        nbt.put_bool("OnGround", self.on_ground.load(Relaxed));
        nbt.put_bool("Invulnerable", self.invulnerable.load(Relaxed));
        nbt.put_int("PortalCooldown", self.portal_cooldown.load(Relaxed) as i32);
        if let Some(custom_name) = &**self.custom_name.load() {
            nbt.put("CustomName", component_to_nbt(custom_name));
        }
        if self.custom_name_visible.load(Relaxed) {
            nbt.put_bool("CustomNameVisible", true);
        }
        if self.is_silent() {
            nbt.put_bool("Silent", true);
        }
        if self.has_no_gravity() {
            nbt.put_bool("NoGravity", true);
        }
        if self.has_glowing_tag.load(Relaxed) {
            nbt.put_bool("Glowing", true);
        }
        let frozen_ticks = self.frozen_ticks.load(Relaxed);
        if frozen_ticks > 0 {
            nbt.put_int("TicksFrozen", frozen_ticks);
        }
        // `set_on_fire` also sets it for real fire.
        if self.has_visual_fire.load(Relaxed) && self.fire_ticks.load(Relaxed) <= 0 {
            nbt.put_bool("HasVisualFire", true);
        }

        let tags = self
            .scoreboard_tags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !tags.is_empty() {
            nbt.put(
                "Tags",
                NbtTag::List(
                    tags.iter()
                        .map(|tag| NbtTag::String(tag.as_str().into()))
                        .collect(),
                ),
            );
        }

        let custom_data = self
            .custom_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !custom_data.is_empty() {
            nbt.put_compound("data", custom_data.clone());
        }

        if let Some(unread) = self.unread_tags.get() {
            for (name, tag) in &unread.child_tags {
                if !nbt.has(name) {
                    nbt.put(name, tag.clone());
                }
            }
            if let Some(age) = unread.get_int("Spigot.ticksLived") {
                let age = age.saturating_add(self.tick_count.load(Relaxed));
                nbt.put_int("Spigot.ticksLived", age);
            }
        }
        drop(custom_data);
        let bukkit_values = self
            .bukkit_values
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !bukkit_values.is_empty() {
            nbt.put_compound("BukkitValues", bukkit_values.clone());
        }
    }

    fn read_placement_nbt(&self, nbt: &NbtCompound) {
        if let Some(position) = nbt.get_list("Pos")
            && position.len() >= 3
        {
            let x = position[0].extract_double().unwrap_or(0.0);
            let y = position[1].extract_double().unwrap_or(0.0);
            let z = position[2].extract_double().unwrap_or(0.0);
            let pos = Vector3::new(
                x.clamp(-MAX_HORIZONTAL_POSITION, MAX_HORIZONTAL_POSITION),
                y.clamp(-MAX_VERTICAL_POSITION, MAX_VERTICAL_POSITION),
                z.clamp(-MAX_HORIZONTAL_POSITION, MAX_HORIZONTAL_POSITION),
            );
            if pos.x.is_finite() && pos.y.is_finite() && pos.z.is_finite() {
                self.set_pos(pos);
                self.last_sent_pos.store(pos);
            }
        }
        if let Some(velocity) = nbt.get_list("Motion")
            && velocity.len() >= 3
        {
            let [x, y, z] = [0, 1, 2].map(|axis| {
                let motion = velocity[axis].extract_double().unwrap_or(0.0);
                if motion.abs() > MAX_LOADED_MOTION {
                    0.0
                } else {
                    motion
                }
            });
            self.velocity.store(Vector3::new(x, y, z));
        }
        if let Some(rotation) = nbt.get_list("Rotation")
            && rotation.len() >= 2
        {
            let yaw = rotation[0].extract_float().unwrap_or(0.0);
            let pitch = rotation[1].extract_float().unwrap_or(0.0);
            if yaw.is_finite() && pitch.is_finite() {
                self.set_rotation(yaw, pitch);
                // TODO: use `pumpkin_util::math::pack_degrees`.
                let yaw_byte = (yaw * 256.0 / 360.0).rem_euclid(256.0) as u8;
                let pitch_byte = (pitch * 256.0 / 360.0).rem_euclid(256.0) as u8;
                self.last_sent_yaw.store(yaw_byte, Relaxed);
                self.last_sent_pitch.store(pitch_byte, Relaxed);
                self.head_yaw.store(yaw);
                self.last_sent_head_yaw.store(yaw_byte, Relaxed);
            }
        }
    }

    pub fn read_nbt_non_mut(&self, nbt: &NbtCompound) {
        self.read_nbt_with_max_air_supply(nbt, breath::MAX_AIR);
    }

    fn read_nbt_with_max_air_supply(&self, nbt: &NbtCompound, max_air_supply: i32) {
        self.read_placement_nbt(nbt);
        self.fire_ticks.store(
            i32::from(nbt.get_numeric_short("Fire").unwrap_or(0)),
            Relaxed,
        );
        self.on_ground
            .store(nbt.get_bool("OnGround").unwrap_or(false), Relaxed);
        self.fall_distance.store(
            nbt.get_numeric_double("fall_distance")
                .or_else(|| nbt.get_numeric_double("FallDistance"))
                .unwrap_or(0.0),
        );
        if self.entity_type != &EntityType::PLAYER {
            let air = nbt
                .get_numeric_short("Air")
                .map_or(max_air_supply, i32::from);
            self.air_supply.store(air, Relaxed);
            self.set_synced_data(tracked_data::entity::DATA_AIR_SUPPLY_ID, VarInt(air));
        }
        self.invulnerable
            .store(nbt.get_bool("Invulnerable").unwrap_or(false), Relaxed);
        self.portal_cooldown
            .store(nbt.get_int("PortalCooldown").unwrap_or(0) as u32, Relaxed);
        if let Some(name) = nbt.get("CustomName") {
            // set_custom_name also updates the synced tracked data
            self.set_custom_name(component_from_nbt(name));
        } else {
            self.clear_custom_name();
        }
        let custom_name_visible = nbt.get_bool("CustomNameVisible").unwrap_or(false);
        if self.custom_name_visible.load(Relaxed) != custom_name_visible {
            self.set_custom_name_visible(custom_name_visible);
        }
        self.set_silent(nbt.get_bool("Silent").unwrap_or(false));
        self.set_has_no_gravity(nbt.get_bool("NoGravity").unwrap_or(false));
        self.set_glowing(nbt.get_bool("Glowing").unwrap_or(false));
        self.frozen_ticks
            .store(nbt.get_int("TicksFrozen").unwrap_or(0), Relaxed);
        self.has_visual_fire
            .store(nbt.get_bool("HasVisualFire").unwrap_or(false), Relaxed);

        let mut custom_data = nbt
            .get_compound("data")
            .or_else(|| nbt.get_compound("PumpkinCustomData"))
            .cloned()
            .unwrap_or_default();
        let bukkit_values = nbt.get_compound("BukkitValues").cloned();
        // Older Pumpkin versions saved the values of plugins as `data`. Their keys have a namespace.
        let bukkit_values = bukkit_values.unwrap_or_else(|| {
            if custom_data.child_tags.keys().all(|key| key.contains(':')) {
                std::mem::take(&mut custom_data)
            } else {
                NbtCompound::new()
            }
        });
        *self
            .custom_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = custom_data;
        *self
            .bukkit_values
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = bukkit_values;

        {
            let mut tags = self
                .scoreboard_tags
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            tags.clear();
            if let Some(tag_list) = nbt.get_list("Tags") {
                tags.extend(
                    tag_list
                        .iter()
                        .filter_map(|tag| tag.extract_string().map(str::to_owned))
                        .take(MAX_SCOREBOARD_TAGS),
                );
            }
        }

        if let Some(team_name) = nbt.get_string("Team") {
            self.join_team(team_name);
        }
    }

    pub(crate) fn join_team(&self, team_name: &str) {
        if self.entity_type == &EntityType::PLAYER {
            return;
        }
        let world = self.world.load();
        let scoreboard_name = self.entity_uuid.to_string();
        let mut scoreboard = world
            .scoreboard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if scoreboard.get_team(team_name).is_none() {
            tracing::warn!(
                "Unable to add entity to team \"{team_name}\" (that team probably doesn't exist)"
            );
            return;
        }
        scoreboard.add_player_to_team(&*world, team_name, scoreboard_name);
    }
}

impl Entity {
    pub(crate) fn base_tick(&self, caller: &dyn EntityBase) {
        // Recomputed during movement/block-collision handling in the same tick.
        let was_in_powder_snow = self.is_in_powder_snow.load(Ordering::Relaxed);
        self.was_in_powder_snow
            .store(was_in_powder_snow, Ordering::Relaxed);
        self.is_in_powder_snow.store(false, Ordering::Relaxed);

        self.tick_portal(caller);
        self.update_fluid_state(caller);
        self.check_out_of_world(caller);
        let fire_ticks = self.fire_ticks.load(Ordering::Relaxed);

        // Check for fire immunity (or if the specific entity is)
        let is_immune = self.is_fire_immune();
        if fire_ticks > 0 {
            if is_immune {
                self.fire_ticks.store(fire_ticks - 4, Ordering::Relaxed);
                if self.fire_ticks.load(Ordering::Relaxed) < 0 {
                    self.extinguish();
                }
            } else {
                // lava deals its own damage.
                if fire_ticks % 20 == 0 && !self.touching_lava.load(Ordering::SeqCst) {
                    caller.damage(caller, 1.0, DamageType::ON_FIRE);
                }

                self.fire_ticks.store(fire_ticks - 1, Ordering::Relaxed);
            }
        }

        // Check if visual fire should be sent
        let should_render_fire = self.fire_ticks.load(Ordering::Relaxed) > 0 && !is_immune;
        self.set_on_fire(should_render_fire);

        let riding_cooldown = self.riding_cooldown.load(Ordering::Relaxed);
        if riding_cooldown > 0 {
            self.riding_cooldown
                .store(riding_cooldown - 1, Ordering::Relaxed);
        }
        self.first_tick.store(false, Ordering::Relaxed);
    }
}

/// Collision boxes and their block positions of one movement scan.
type ScanBuffers = (Vec<BoundingBox>, Vec<(usize, BlockPos)>);

thread_local! {
    /// Buffers reused by the movement collision scans of this thread (Lithium-style
    /// allocation-free collision loops); they hold no data between scans.
    static SCAN_BUFFERS: std::cell::RefCell<ScanBuffers> =
        const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
}

/// Runs `f` with two empty buffers, the thread's reused ones while
/// `collision_scan_buffers` is on. A nested call gets fresh buffers.
pub(crate) fn with_scan_buffers<R>(
    f: impl FnOnce(&mut Vec<BoundingBox>, &mut Vec<(usize, BlockPos)>) -> R,
) -> R {
    /// Larger buffers are not kept, so one huge scan does not hold memory.
    const KEEP: usize = 1024;
    if !pumpkin_util::lith::COLLISION_SCAN_BUFFERS.on() {
        return f(&mut Vec::new(), &mut Vec::new());
    }
    let (mut collisions, mut positions) = SCAN_BUFFERS.with_borrow_mut(std::mem::take);
    collisions.clear();
    positions.clear();
    let result = f(&mut collisions, &mut positions);
    if collisions.capacity() <= KEEP && positions.capacity() <= KEEP {
        SCAN_BUFFERS.set((collisions, positions));
    }
    result
}

impl EntityBase for Entity {
    fn tick(&self, caller: &dyn EntityBase, _server: &Server) {
        self.update_last_pos();
        self.base_tick(caller);
    }

    fn get_entity(&self) -> &Entity {
        self
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl<T: EntityBase + ?Sized> NBTStorage for T {
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        EntityBase::write_nbt(self, nbt);
    }

    fn read_nbt_non_mut(&self, nbt: &NbtCompound) {
        EntityBase::read_nbt_non_mut(self, nbt);
    }
}

pub trait NBTStorage: Send + Sync {
    fn write_nbt(&self, _nbt: &mut NbtCompound) {}

    fn read_nbt(&mut self, nbt: &mut NbtCompound) {
        self.read_nbt_non_mut(nbt);
    }

    fn read_nbt_non_mut(&self, _nbt: &NbtCompound) {}
}

pub trait NBTStorageInit: Send + Sync + Sized {
    fn create_from_nbt(_nbt: &mut NbtCompound) -> Option<Self> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Represents various entity flags that are sent in entity metadata.
///
/// These flags are used by the client to modify the rendering of entities based on their current state.
///
/// **Purpose:**
///
/// This enum provides a more type-safe and readable way to represent entity flags compared to using raw integer values.
pub enum Flag {
    /// Indicates if the entity is on fire.
    OnFire = 0,
    /// Indicates if the entity is sneaking.
    Sneaking = 1,
    /// Indicates if the entity is sprinting.
    Sprinting = 3,
    /// Indicates if the entity is swimming.
    Swimming = 4,
    /// Indicates if the entity is invisible.
    Invisible = 5,
    /// Indicates if the entity is glowing.
    Glowing = 6,
    /// Indicates if the entity is flying due to a fall.
    FallFlying = 7,
}

impl Flag {
    #[must_use]
    pub const fn to_bedrock(&self) -> Option<u32> {
        match self {
            Self::OnFire => Some(entity_data_flag::ON_FIRE),
            Self::Sneaking => Some(entity_data_flag::SNEAKING),
            Self::Sprinting => Some(entity_data_flag::SPRINTING),
            Self::Swimming => Some(entity_data_flag::SWIMMING),
            Self::Invisible => Some(entity_data_flag::INVISIBLE),
            Self::FallFlying => Some(entity_data_flag::GLIDING),
            Self::Glowing => None,
        }
    }
}

pub(crate) fn interact_with_shears(
    target: &(impl EntityBase + ?Sized),
    player: &Arc<Player>,
    stack: &mut ItemStack,
    hand: pumpkin_util::Hand,
) -> Option<bool> {
    if stack.item != &pumpkin_data::item::Item::SHEARS {
        return None;
    }
    if let Some(sheared) = target
        .get_entity()
        .shear_off_all_leash_connections(target, Some((player, hand)))
    {
        if sheared {
            let _ = player.damage_held_stack(stack, 1, hand);
        }
        return Some(sheared);
    }
    let mob = target.get_mob()?;
    if mob.can_shear_equipment(player) && !player.get_entity().is_sneaking() {
        mob.attempt_to_shear_equipment(player, stack, hand)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn concurrent_leash_shearing_drops_one_lead_per_connection()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::{ai::test_support::world, passive::snow_golem::SnowGolemEntity};
        use std::sync::{Barrier, atomic::AtomicUsize};

        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let golem = SnowGolemEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.5, 64.0, 0.5),
            &EntityType::SNOW_GOLEM,
        ));
        let holder: Arc<dyn EntityBase> = SnowGolemEntity::new(Entity::new(
            world.clone(),
            Vector3::new(4.5, 64.0, 0.5),
            &EntityType::SNOW_GOLEM,
        ));
        let removals = AtomicUsize::new(0);
        for _ in 0..16 {
            golem.get_entity().attach_leash(&holder);
            let barrier = Barrier::new(8);
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        barrier.wait();
                        if golem.get_entity().drop_leash_from_shearing(None, None) {
                            removals.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                }
            });
        }
        assert_eq!(removals.load(Ordering::Relaxed), 16);
        let leads: usize = world
            .entities
            .load()
            .iter()
            .filter_map(|entity| entity.cast_any().downcast_ref::<item::ItemEntity>())
            .map(|item| {
                let stack = item
                    .get_item_stack()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if stack.item == &pumpkin_data::item::Item::LEAD {
                    usize::from(stack.item_count)
                } else {
                    0
                }
            })
            .sum();
        assert_eq!(leads, 16);
        world.level.shutdown().await;
        Ok(())
    }

    #[test]
    fn equipment_break_status_maps_all_slots() {
        // Status bytes from vanilla EntityEvent: mainhand=47, offhand=48,
        // head=49, chest=50, legs=51, feet=52, body=65, saddle=68.
        let cases: &[(&EquipmentSlot, u8)] = &[
            (&EquipmentSlot::MAIN_HAND, EntityStatus::MainhandBreak as u8),
            (&EquipmentSlot::OFF_HAND, EntityStatus::OffhandBreak as u8),
            (&EquipmentSlot::HEAD, EntityStatus::HeadBreak as u8),
            (&EquipmentSlot::CHEST, EntityStatus::ChestBreak as u8),
            (&EquipmentSlot::LEGS, EntityStatus::LegsBreak as u8),
            (&EquipmentSlot::FEET, EntityStatus::FeetBreak as u8),
            (&EquipmentSlot::BODY, EntityStatus::BodyBreak as u8),
            (&EquipmentSlot::SADDLE, EntityStatus::SaddleBreak as u8),
        ];
        for (i, (slot, expected)) in cases.iter().enumerate() {
            assert_eq!(
                equipment_break_status(slot) as u8,
                *expected,
                "status mismatch at index {i}"
            );
        }
    }

    #[test]
    fn entity_type_bedrock_identifier_mappings() {
        assert_eq!(
            entity_type_to_bedrock_identifier(&EntityType::EXPERIENCE_ORB),
            "minecraft:xp_orb"
        );
        assert_eq!(
            entity_type_to_bedrock_identifier(&EntityType::FISHING_BOBBER),
            "minecraft:fishing_hook"
        );
        assert_eq!(
            entity_type_to_bedrock_identifier(&EntityType::EVOKER_FANGS),
            "minecraft:evocation_fang"
        );
        assert_eq!(
            entity_type_to_bedrock_identifier(&EntityType::TRIDENT),
            "minecraft:thrown_trident"
        );
        assert_eq!(
            entity_type_to_bedrock_identifier(&EntityType::FIREWORK_ROCKET),
            "minecraft:fireworks_rocket"
        );
        assert_eq!(
            entity_type_to_bedrock_identifier(&EntityType::EYE_OF_ENDER),
            "minecraft:eye_of_ender_signal"
        );
        assert_eq!(
            entity_type_to_bedrock_identifier(&EntityType::ZOMBIE_VILLAGER),
            "minecraft:zombie_villager_v2"
        );
        assert_eq!(entity_type_to_bedrock_identifier(&EntityType::COW), "cow");
    }

    #[tokio::test]
    async fn drop_leash_drops_when_the_holder_is_gone() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        let pos = Vector3::new(0.0, 64.0, 0.0);
        let cow = Entity::new(world.clone(), pos, &EntityType::COW);
        let knot: Arc<dyn EntityBase> = Arc::new(LeashKnotEntity::new(Entity::new(
            world.clone(),
            pos,
            &EntityType::LEASH_KNOT,
        )));
        cow.attach_leash(&knot);
        drop(knot);
        assert!(cow.drop_leash());
        assert!(!cow.has_leash_data());
        world.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn unleash_held_by_keeps_a_leash_moved_to_another_holder()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        let pos = Vector3::new(0.0, 64.0, 0.0);
        let knot = |world: &Arc<crate::world::World>| -> Arc<dyn EntityBase> {
            Arc::new(LeashKnotEntity::new(Entity::new(
                world.clone(),
                pos,
                &EntityType::LEASH_KNOT,
            )))
        };
        let old_knot = knot(&world);
        let new_holder = knot(&world);
        let cow = Entity::new(world.clone(), pos, &EntityType::COW);
        cow.attach_leash(&old_knot);
        cow.attach_leash(&new_holder);
        assert!(!cow.release_leash(Some(&old_knot), false));
        assert_eq!(
            cow.get_leash_holder()
                .map(|holder| holder.get_entity().entity_id),
            Some(new_holder.get_entity().entity_id)
        );
        world.level.shutdown().await;
        Ok(())
    }
}

#[cfg(test)]
mod dimension_tests {
    use pumpkin_data::entity::{EntityPose, EntityType};
    use pumpkin_util::math::vector3::Vector3;

    use super::{Entity, EntityBase};
    use crate::entity::ai::test_support::world;
    use crate::entity::decoration::armor_stand::ArmorStandEntity;
    use crate::entity::interaction::InteractionEntity;
    use crate::entity::mob::warden::WardenEntity;
    use crate::entity::passive::sniffer::{SnifferEntity, SnifferState};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[tokio::test]
    async fn special_sizes_match_vanilla() -> TestResult {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let at =
            |entity_type| Entity::new(world.clone(), Vector3::new(0.0, 64.0, 0.0), entity_type);

        // Interaction keeps its own size when moved
        let interaction = InteractionEntity::new(at(&EntityType::INTERACTION));
        interaction.set_width(2.0);
        interaction.set_height(3.0);
        interaction.entity.set_pos(Vector3::new(10.0, 70.0, 0.0));
        let aabb = interaction.entity.bounding_box.load();
        assert!(close(aabb.min.x, 9.0) && close(aabb.max.y, 73.0));

        // Small stand 0.25 x 0.9875, marker 0 x 0
        let stand = ArmorStandEntity::new(at(&EntityType::ARMOR_STAND));
        stand.set_small(true);
        let size = stand.get_entity().entity_dimension.load();
        assert!(close(f64::from(size.width), 0.25) && close(f64::from(size.height), 0.9875));
        stand.set_marker(true);
        let aabb = stand.get_entity().bounding_box.load();
        assert!(close(aabb.max.y, aabb.min.y) && close(aabb.max.x, aabb.min.x));

        // Warden 1 high while emerging, 2.9 again after
        let warden = WardenEntity::new(at(&EntityType::WARDEN));
        let entity = &warden.mob_entity.living_entity.entity;
        entity.set_pose(EntityPose::Emerging);
        assert!(close(f64::from(entity.entity_dimension.load().height), 1.0));
        entity.set_pose(EntityPose::Standing);
        assert!(close(f64::from(entity.entity_dimension.load().height), 2.9));

        // Sniffer 1.35 high while digging
        let sniffer = SnifferEntity::new(at(&EntityType::SNIFFER));
        sniffer.set_state(SnifferState::Digging);
        let entity = &sniffer.mob_entity.living_entity.entity;
        assert!(close(
            f64::from(entity.entity_dimension.load().height),
            1.35
        ));
        sniffer.set_state(SnifferState::Idling);
        assert!(close(
            f64::from(entity.entity_dimension.load().height),
            1.75
        ));

        // Wind charge box starts 0.15 below its position
        let charge = at(&EntityType::WIND_CHARGE);
        assert!(close(charge.bounding_box.load().min.y, 63.85));

        world.level.shutdown().await;
        Ok(())
    }
}

#[cfg(test)]
mod velocity_sync_tests {
    use pumpkin_data::entity::EntityType;
    use pumpkin_util::math::vector3::Vector3;

    use super::Entity;
    use crate::entity::ai::test_support::world;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[tokio::test]
    async fn player_motion_cutoff_and_send_filter_match_vanilla() -> TestResult {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let player = Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 0.0),
            &EntityType::PLAYER,
        );

        // Horizontal speed squared under 9e-6 stops, 0.002 + 0.002 stays
        player.velocity.store(Vector3::new(0.002, 0.0, 0.002));
        player.check_zero_velo();
        assert_eq!(player.velocity.load(), Vector3::default());
        player.velocity.store(Vector3::new(0.0025, 0.0, 0.0025));
        player.check_zero_velo();
        assert_eq!(player.velocity.load().x, 0.0025);

        // Changes up to 1e-7 squared are not sent, stopping always is
        player.last_sent_velocity.store(Vector3::new(0.1, 0.0, 0.0));
        player.velocity.store(Vector3::new(0.1003, 0.0, 0.0));
        assert!(!player.velocity_changed_since_sent());
        player.velocity.store(Vector3::new(0.1004, 0.0, 0.0));
        assert!(player.velocity_changed_since_sent());
        player
            .last_sent_velocity
            .store(Vector3::new(0.0001, 0.0, 0.0));
        player.velocity.store(Vector3::default());
        assert!(player.velocity_changed_since_sent());

        world.level.shutdown().await;
        Ok(())
    }
}
// At the end of the file: server/regions/stamp_audit.rs stops reading a file at its first
// `#[cfg(test)]` + `mod`, so a test module declared at the top would hide the code below it.
#[cfg(test)]
mod remove_event_tests;
