use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crossbeam::atomic::AtomicCell;

use crate::entity::player::Player;
use crate::entity::vehicle::minecart::container::{self, MinecartInventory};
use crate::entity::{Entity, EntityBase, living::LivingEntity};
use crate::server::Server;
use crate::world::World;
use crate::world::game_event::GameEventContext;

use pumpkin_data::Block;
use pumpkin_data::damage::DamageType;
use pumpkin_data::data_component_impl::CustomNameImpl;
use pumpkin_data::entity::EntityType;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::tag::Taggable;
use pumpkin_data::translation;
use pumpkin_inventory::Inventory;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::java::client::play::Metadata;
use pumpkin_util::GameMode;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;

use crate::entity::vehicle::vehicle::VehicleEntity;

const FRONT_SEAT_OFFSET: f32 = 0.2;
const BACK_SEAT_OFFSET: f32 = -0.6;
const ANIMAL_SEAT_SHIFT: f32 = 0.2;
const CHEST_BOAT_CONTAINER_SIZE: usize = 27;

#[must_use]
pub const fn is_chest_boat(entity_type: &EntityType) -> bool {
    entity_type.id == EntityType::ACACIA_CHEST_BOAT.id
        || entity_type.id == EntityType::BAMBOO_CHEST_RAFT.id
        || entity_type.id == EntityType::BIRCH_CHEST_BOAT.id
        || entity_type.id == EntityType::CHERRY_CHEST_BOAT.id
        || entity_type.id == EntityType::DARK_OAK_CHEST_BOAT.id
        || entity_type.id == EntityType::JUNGLE_CHEST_BOAT.id
        || entity_type.id == EntityType::MANGROVE_CHEST_BOAT.id
        || entity_type.id == EntityType::OAK_CHEST_BOAT.id
        || entity_type.id == EntityType::PALE_OAK_CHEST_BOAT.id
        || entity_type.id == EntityType::POPLAR_CHEST_BOAT.id
        || entity_type.id == EntityType::SPRUCE_CHEST_BOAT.id
}

/// Vanilla `AbstractBoat.Status`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum BoatStatus {
    /// The height of the water surface at the boat.
    InWater(f64),
    UnderWater,
    UnderFlowingWater,
    /// The mean friction of the blocks below.
    OnLand(f32),
    InAir,
}

pub struct BoatEntity {
    pub vehicle: VehicleEntity,
    ticks_underwater: AtomicCell<f32>,
    /// Where the last tick found the boat.
    status: AtomicCell<Option<BoatStatus>>,
    /// The vertical speed of the last move.
    last_y_speed: AtomicCell<f64>,
    left_paddle_moving: AtomicBool,
    right_paddle_moving: AtomicBool,
    inventory: Option<Arc<MinecartInventory>>,
}

impl BoatEntity {
    #[must_use]
    pub fn new(mut entity: Entity) -> Self {
        entity.blocks_building = true;
        let inventory = is_chest_boat(entity.entity_type)
            .then(|| Arc::new(MinecartInventory::new(CHEST_BOAT_CONTAINER_SIZE)));
        Self {
            vehicle: VehicleEntity::new(entity),
            ticks_underwater: AtomicCell::new(0.0),
            status: AtomicCell::new(None),
            last_y_speed: AtomicCell::new(0.0),
            left_paddle_moving: AtomicBool::new(false),
            right_paddle_moving: AtomicBool::new(false),
            inventory,
        }
    }

    const fn max_passengers(&self) -> usize {
        if self.inventory.is_some() { 1 } else { 2 }
    }

    /// The surface of the water in the block at `pos`, `None` without water.
    fn water_surface(world: &World, pos: &BlockPos) -> Option<(f64, bool)> {
        if !world.fluid_state_has_tag(pos, &pumpkin_data::tag::Fluid::MINECRAFT_WATER) {
            return None;
        }
        let (fluid, state) = world.get_fluid_and_fluid_state(pos);
        let height = world.get_fluid_height(pos, fluid, &state);
        Some((f64::from(pos.0.y) + f64::from(height), state.is_source))
    }

    /// The blocks over the footprint of `area` from the height `from` to `to`.
    fn layer(area: &BoundingBox, from: f64, to: f64) -> impl Iterator<Item = BlockPos> {
        let min = BlockPos::new(
            area.min.x.floor() as i32,
            from.floor() as i32,
            area.min.z.floor() as i32,
        );
        let max = BlockPos::new(
            area.max.x.ceil() as i32 - 1,
            to.ceil() as i32 - 1,
            area.max.z.ceil() as i32 - 1,
        );
        BlockPos::iterate(min, max)
    }

    /// Vanilla `AbstractBoat.getStatus`.
    fn find_status(&self, world: &World) -> BoatStatus {
        let area = self.vehicle.entity.bounding_box.load();
        // `isUnderwater`
        let top = area.max.y + 0.001;
        let mut under_water = false;
        for pos in Self::layer(&area, area.max.y, top) {
            if let Some((surface, is_source)) = Self::water_surface(world, &pos)
                && top < surface
            {
                if !is_source {
                    return BoatStatus::UnderFlowingWater;
                }
                under_water = true;
            }
        }
        if under_water {
            return BoatStatus::UnderWater;
        }
        // `checkInWater`
        let mut level: Option<f64> = None;
        let mut in_water = false;
        for pos in Self::layer(&area, area.min.y, area.min.y + 0.001) {
            if let Some((surface, _)) = Self::water_surface(world, &pos) {
                level = Some(level.map_or(surface, |level| level.max(surface)));
                in_water |= area.min.y < surface;
            }
        }
        if in_water && let Some(level) = level {
            return BoatStatus::InWater(level);
        }
        match Self::ground_friction(world, &area) {
            Some(friction) if friction > 0.0 => BoatStatus::OnLand(friction),
            _ => BoatStatus::InAir,
        }
    }

    /// Vanilla `AbstractBoat.getGroundFriction`.
    fn ground_friction(world: &World, area: &BoundingBox) -> Option<f32> {
        let below = BoundingBox::new(
            Vector3::new(area.min.x, area.min.y - 0.001, area.min.z),
            Vector3::new(area.max.x, area.min.y, area.max.z),
        );
        // A fence below is higher than its block.
        let min_y = below.min.y.floor() as i32 - 1;
        let mut sum = 0.0;
        let mut count = 0u16;
        for pos in Self::layer(area, f64::from(min_y), area.min.y) {
            let (block, state) = world.get_block_and_state(&pos);
            if block != &Block::LILY_PAD
                && state
                    .get_block_collision_shapes_at(&pos)
                    .any(|shape| shape.at_pos(pos).intersects(&below))
            {
                sum += block.slipperiness;
                count += 1;
            }
        }
        (count > 0).then(|| sum / f32::from(count))
    }

    /// Vanilla `AbstractBoat.getWaterLevelAbove`.
    fn water_level_above(&self, world: &World) -> f64 {
        let area = self.vehicle.entity.bounding_box.load();
        let from = area.max.y.floor() as i32;
        let to = (area.max.y - self.last_y_speed.load()).ceil() as i32;
        for y in from..to {
            let surface = Self::layer(&area, f64::from(y), f64::from(y + 1))
                .filter_map(|pos| Self::water_surface(world, &pos))
                .fold(0.0, |highest: f64, (surface, _)| {
                    highest.max(surface - f64::from(y))
                });
            if surface < 1.0 {
                return f64::from(y) + surface;
            }
        }
        f64::from(to + 1)
    }

    /// Vanilla `AbstractBoat.floatBoat`: the speed of the next move, after a boat that fell into
    /// water was put on its surface.
    fn float(&self, caller: &dyn EntityBase, world: &World, old: Option<BoatStatus>) {
        let entity = &self.vehicle.entity;
        let status = self.status.load().unwrap_or(BoatStatus::InAir);
        if old == Some(BoatStatus::InAir)
            && !matches!(status, BoatStatus::InAir | BoatStatus::OnLand(_))
        {
            let pos = entity.pos.load();
            let target = self.water_level_above(world) - f64::from(entity.height()) + 0.101;
            let moved = entity
                .bounding_box
                .load()
                .shift(Vector3::new(0.0, target - pos.y, 0.0));
            if world.no_collision(caller, moved) {
                entity.set_pos(Vector3::new(pos.x, target, pos.z));
                let velocity = entity.velocity.load();
                entity
                    .velocity
                    .store(Vector3::new(velocity.x, 0.0, velocity.z));
                self.last_y_speed.store(0.0);
            }
            self.status
                .store(Some(BoatStatus::InWater(entity.bounding_box.load().max.y)));
            return;
        }
        let velocity = floating_velocity(
            entity.velocity.load(),
            status,
            entity.pos.load().y,
            f64::from(entity.height()),
            self.get_gravity(),
        );
        entity.velocity.store(velocity);
    }

    /// Vanilla `Entity.ejectPassengers`: the last one first.
    fn eject_passengers(&self) {
        let entity = &self.vehicle.entity;
        let riders: Vec<i32> = entity
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .rev()
            .map(|passenger| passenger.get_entity().entity_id)
            .collect();
        for rider in riders {
            entity.remove_passenger(rider);
        }
    }

    /// The end of vanilla `AbstractBoat.tick`: `getEntities(this, bb.inflate(0.2F, -0.01F,
    /// 0.2F), pushableBy(this))` in section order (players among the other entities). While no
    /// player steers, living entities that fit board until the boat is full; the others are
    /// pushed.
    fn pick_up_or_push(&self, caller: &dyn EntityBase) {
        let entity = &self.vehicle.entity;
        let world = entity.world.load();
        let area = entity.bounding_box.load().expand(
            f64::from(0.2f32),
            f64::from(-0.01f32),
            f64::from(0.2f32),
        );
        let own_team = caller.get_team();
        let found: Vec<_> = world.get_entities_and_parts(Some(caller), &area, |other| {
            !other.is_spectator()
                && other.is_pushable()
                && crate::entity::living::is_allowed_by_team_rules(
                    own_team.as_ref(),
                    other.get_team().as_ref(),
                )
        });
        if found.is_empty() {
            return;
        }
        let add_new_passengers = self
            .get_controlling_passenger()
            .is_none_or(|passenger| passenger.get_player().is_none());
        for other in found {
            if other.has_passenger(caller) {
                continue;
            }
            let passengers = entity
                .passengers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len();
            let boards = add_new_passengers
                && passengers < self.max_passengers()
                && !other.is_passenger()
                && other.get_entity().width() < entity.width()
                && other.get_living_entity().is_some()
                && !other
                    .get_entity()
                    .entity_type
                    .has_tag(&pumpkin_data::tag::EntityType::MINECRAFT_CANNOT_BE_PUSHED_ONTO_BOATS);
            if boards {
                // `startRiding`: `canAddPassenger` (room, and not under water) and `canRide`.
                if !entity.is_submerged_in_water() {
                    crate::entity::vehicle::minecart::AbstractMinecart::start_riding(
                        entity, &world, other,
                    );
                }
            } else {
                self.push(other.as_ref());
            }
        }
    }

    pub fn open_custom_inventory_screen(&self, player: &Arc<Player>) -> bool {
        let Some(inventory) = &self.inventory else {
            return false;
        };
        let entity_type = self.vehicle.entity.entity_type;
        let bedrock_key = if entity_type.id == EntityType::BAMBOO_CHEST_RAFT.id {
            translation::bedrock::ENTITY_CHEST_RAFT_NAME
        } else {
            translation::bedrock::ENTITY_CHEST_BOAT_NAME
        };
        let title = TextComponent::translate_cross(
            format!("entity.minecraft.{}", entity_type.resource_name),
            bedrock_key,
            [],
        );
        let opened = container::open(&self.vehicle.entity, player, inventory, title, false);
        if opened {
            let world = self.vehicle.entity.world.load();
            world.emit_game_event_with_context(
                GameEvent::ContainerOpen.name(),
                self.vehicle.entity.pos.load(),
                &GameEventContext {
                    source_entity: Some(player.as_ref()),
                },
            );
        }
        opened
    }

    pub fn set_paddles(&self, left: bool, right: bool) {
        self.left_paddle_moving.store(left, Ordering::Relaxed);
        self.right_paddle_moving.store(right, Ordering::Relaxed);

        self.vehicle.entity.send_meta_data(
            &[
                Metadata::new(pumpkin_data::tracked_data::boat::ID_PADDLE_LEFT, left),
                Metadata::new(pumpkin_data::tracked_data::boat::ID_PADDLE_RIGHT, right),
            ],
            None,
        );
    }
}

/// The friction, gravity and buoyancy of vanilla `AbstractBoat.floatBoat`.
fn floating_velocity(
    velocity: Vector3<f64>,
    status: BoatStatus,
    y: f64,
    height: f64,
    gravity: f64,
) -> Vector3<f64> {
    let (friction, fall, buoyancy) = match status {
        BoatStatus::InWater(level) => (0.9, -gravity, (level - y) / height),
        BoatStatus::UnderFlowingWater => (0.9, -7.0e-4, 0.0),
        BoatStatus::UnderWater => (0.45, -gravity, 0.01),
        BoatStatus::InAir => (0.9, -gravity, 0.0),
        BoatStatus::OnLand(friction) => (f64::from(friction), -gravity, 0.0),
    };
    let mut y_speed = velocity.y + fall;
    if buoyancy > 0.0 {
        y_speed = buoyancy.mul_add(gravity / 0.65, y_speed) * 0.75;
    }
    Vector3::new(velocity.x * friction, y_speed, velocity.z * friction)
}

impl EntityBase for BoatEntity {
    fn get_gravity(&self) -> f64 {
        if self.vehicle.entity.has_no_gravity() {
            return 0.0;
        }
        super::DEFAULT_GRAVITY
    }

    fn passenger_attachment_point(
        &self,
        passenger: &dyn EntityBase,
        index: usize,
    ) -> Option<Vector3<f64>> {
        let entity = self.get_entity();
        let seats = entity.entity_type.boat?;
        let mut offset = seats.single_passenger_x_offset;
        let passenger_count = entity
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        if passenger_count > 1 {
            offset = if index == 0 {
                FRONT_SEAT_OFFSET
            } else {
                BACK_SEAT_OFFSET
            };
            if passenger
                .get_mob()
                .and_then(|mob| mob.as_animal())
                .is_some()
            {
                offset += ANIMAL_SEAT_SHIFT;
            }
        }
        Some(crate::entity::attachment_point(
            [0.0, seats.ride_height, f64::from(offset)],
            1.0,
            entity.yaw.load(),
        ))
    }

    fn get_controlling_passenger(&self) -> Option<Arc<dyn EntityBase>> {
        self.get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .first()
            .filter(|passenger| passenger.get_living_entity().is_some())
            .cloned()
    }

    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        if let Some(inventory) = &self.inventory {
            inventory.write_nbt(nbt);
        }
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        if let Some(inventory) = &self.inventory {
            inventory.read_nbt(nbt);
        }
    }

    fn dismount_location_for_passenger(&self, passenger: &dyn EntityBase) -> Vector3<f64> {
        crate::entity::dismount_helper::boat_dismount_location(&self.vehicle.entity, passenger)
    }

    /// Vanilla `AbstractBoat.checkFallDamage`: no `fallOn`, water below stops the fall.
    fn check_fall_damage(&self, caller: &dyn EntityBase, y_motion: f64, on_ground: bool) {
        let entity = &self.vehicle.entity;
        self.last_y_speed.store(entity.velocity.load().y);
        if caller.is_passenger() {
            return;
        }
        if on_ground {
            entity.fall_distance.store(0.0);
            return;
        }
        let water_below = entity.world.load().fluid_state_has_tag(
            &entity.block_pos.load().down(),
            &pumpkin_data::tag::Fluid::MINECRAFT_WATER,
        );
        if !water_below && y_motion < 0.0 {
            entity
                .fall_distance
                .store(entity.fall_distance.load() - f64::from(y_motion as f32));
        }
    }

    fn get_entity(&self) -> &Entity {
        &self.vehicle.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn has_container_inventory(&self) -> bool {
        self.inventory.is_some()
    }

    fn get_container_inventory(&self) -> Option<Arc<dyn Inventory>> {
        let container = self.inventory.as_ref()?;
        if container.has_loot_table() {
            let world = self.vehicle.entity.world.load();
            container.unpack_loot(&crate::world::loot::LootContextParameters {
                world: Some(&world),
                position: Some(self.vehicle.entity.pos.load()),
                ..Default::default()
            });
        }
        Some(container.clone() as Arc<dyn Inventory>)
    }

    fn tick(&self, caller: &dyn EntityBase, _server: &Server) {
        // Like minecarts: the tracker syncs the velocity, `velocity_dirty` marks pushes.
        let entity = &self.vehicle.entity;
        entity.update_last_pos();
        let world = entity.world.load_full();
        let status = self.find_status(&world);
        let old_status = self.status.swap(Some(status));
        if matches!(
            status,
            BoatStatus::UnderWater | BoatStatus::UnderFlowingWater
        ) {
            let ticks = (self.ticks_underwater.load() + 1.0).min(60.0);
            self.ticks_underwater.store(ticks);
            if ticks >= 60.0 {
                self.eject_passengers();
            }
        } else {
            self.ticks_underwater.store(0.0);
        }

        self.vehicle.tick();
        // Vanilla `super.tick()`, after the hurt/damage decay: portal, fluids (lava), void, fire.
        entity.base_tick(caller);
        if entity.is_removed() {
            return;
        }

        // The client of a player who steers moves the boat.
        if self
            .get_controlling_passenger()
            .is_some_and(|passenger| passenger.get_player().is_some())
        {
            // A push that was not sent yet stays: the tracker sends it at the end of the tick.
            if !entity.velocity_dirty.load(Ordering::SeqCst)
                && !entity.sync_velocity.load(Ordering::SeqCst)
            {
                entity.velocity.store(Vector3::default());
            }
        } else {
            self.float(caller, &world, old_status);
            entity.move_entity(caller, entity.velocity.load());
        }
        entity.tick_block_collisions(caller);
        if entity.is_removed() {
            return;
        }
        self.vehicle.fire_moved(self.vehicle.last_location.load());
        self.pick_up_or_push(caller);
    }

    /// Vanilla `AbstractBoat.push`.
    fn push(&self, other: &dyn EntityBase) {
        let this_box = self.vehicle.entity.bounding_box.load();
        let other_entity = other.get_entity();
        let other_box = other_entity.bounding_box.load();
        let touches = if other.cast_any().is::<Self>() {
            other_box.min.y < this_box.max.y
        } else {
            other_box.min.y <= this_box.min.y
        };
        if touches
            && (self.is_passenger_of_same_vehicle(other)
                || self.vehicle.collision_allowed(other_entity))
        {
            crate::entity::push_apart(self, other);
        }
    }

    fn can_hit(&self) -> bool {
        self.vehicle.entity.is_alive()
    }

    fn is_collidable(&self, _entity: Option<&dyn EntityBase>) -> bool {
        true
    }

    fn max_passengers(&self) -> usize {
        self.max_passengers()
    }

    fn damage_with_context(
        &self,
        _caller: &dyn EntityBase,
        amount: f32,
        damage_type: DamageType,
        _position: Option<Vector3<f64>>,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> bool {
        let creative = cause
            .and_then(EntityBase::get_player)
            .is_some_and(|player| player.gamemode.load() == GameMode::Creative);
        let was_alive = self.vehicle.entity.is_alive();

        let damaged = self
            .vehicle
            .damage_with_context(amount, damage_type, source, cause);

        if was_alive && !creative && self.vehicle.entity.is_removed() {
            let world = self.vehicle.entity.world.load();
            if world.level_info.load().game_rules.entity_drops {
                let position = self.vehicle.entity.block_pos.load();
                if let Some(container) = &self.inventory
                    && container.claim_drops()
                {
                    container.unpack_loot(&crate::world::loot::LootContextParameters {
                        world: Some(&world),
                        position: Some(self.vehicle.entity.pos.load()),
                        ..Default::default()
                    });
                    let inventory: Arc<dyn Inventory> = container.clone();
                    world.scatter_inventory(&position, &inventory);
                }
                if let Some(item) =
                    Item::from_registry_key(self.vehicle.entity.entity_type.resource_name)
                {
                    let mut stack = ItemStack::new(1, item);
                    if let Some(custom_name) = self.vehicle.entity.custom_name.load().as_ref() {
                        stack.set_data_component(CustomNameImpl {
                            name: custom_name.clone(),
                        });
                    }
                    world.drop_stack(&position, stack);
                }
            }
        }

        damaged
    }

    fn interact(&self, player: &Arc<Player>, _item_stack: &mut ItemStack) -> bool {
        let can_add_passenger = self.ticks_underwater.load() < 60.0
            && !player.get_entity().has_vehicle()
            && self
                .vehicle
                .entity
                .passengers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
                < self.max_passengers();

        if self.inventory.is_some() && (!can_add_passenger || player.get_entity().is_sneaking()) {
            let _ = self.open_custom_inventory_screen(player);
            return true;
        }

        if player.get_entity().is_sneaking() || !can_add_passenger {
            return false;
        }

        let world = self.vehicle.entity.world.load();
        let Some(vehicle) = world.get_entity_by_id(self.vehicle.entity.entity_id) else {
            return false;
        };

        let Some(passenger) = world.get_player_by_id(player.entity_id()) else {
            return false;
        };

        // TODO: vanilla `Entity.startRiding` also sets the rider's pose to standing and emits
        // `ENTITY_MOUNT`, like the minecart `start_riding`; a picked-up mob drops its leash.
        self.vehicle
            .entity
            .add_passenger(vehicle, passenger as Arc<dyn EntityBase>);

        true
    }

    fn set_paddle_state(&self, left: bool, right: bool) {
        self.set_paddles(left, right);
    }
    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }

    // TODO: vanilla `AbstractBoat.push` only lets an entity at or below the boat's bottom
    // (another boat: below its top) push it.
    fn is_pushable(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod float_tests {
    use super::*;
    use crate::entity::ai::test_support::server;
    use pumpkin_data::dimension::Dimension;
    use pumpkin_util::math::vector2::Vector2;
    use pumpkin_world::{chunk::ChunkData, world::BlockFlags};

    const FLAGS: BlockFlags =
        BlockFlags::SKIP_BLOCK_ADDED_CALLBACK.union(BlockFlags::UPDATE_KNOWN_SHAPE);

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_boat_falls_floats_on_water_and_burns_in_lava()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let server = server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        for x in -1..=1 {
            for z in -1..=1 {
                world
                    .level
                    .loaded_chunks
                    .insert(Vector2::new(x, z), ChunkData::empty_sync(x, z));
            }
        }
        let pool = |x: i32, block: &Block| {
            for pos in BlockPos::iterate(BlockPos::new(x, 60, 4), BlockPos::new(x + 4, 63, 8)) {
                let state = if pos.0.y == 60 {
                    Block::STONE.default_state.id
                } else {
                    block.default_state.id
                };
                world.set_block_state(&pos, state, FLAGS);
            }
        };
        let boat_at = |x: f64, y: f64| {
            let boat = Arc::new(BoatEntity::new(Entity::new(
                world.clone(),
                Vector3::new(x, y, 6.5),
                &EntityType::OAK_BOAT,
            )));
            world.spawn_entity(boat.clone());
            boat
        };

        pool(2, &Block::WATER);
        let boat = boat_at(4.5, 67.0);
        for _ in 0..200 {
            boat.tick(boat.as_ref(), &server);
        }
        let y = boat.vehicle.entity.pos.load().y;
        assert!((63.0..64.0).contains(&y), "the boat floats at {y}");
        assert!(matches!(boat.status.load(), Some(BoatStatus::InWater(_))));
        assert!(boat.ticks_underwater.load() < 60.0);
        assert!(boat.vehicle.entity.is_alive());

        pool(9, &Block::LAVA);
        let burning = boat_at(11.5, 64.0);
        for _ in 0..40 {
            if burning.vehicle.entity.is_removed() {
                break;
            }
            burning.tick(burning.as_ref(), &server);
        }
        assert!(burning.vehicle.entity.is_removed());
        Ok(())
    }

    #[test]
    fn flowing_water_drags_a_sunk_boat_down_slowly() {
        let start = Vector3::new(1.0, 0.0, 0.0);
        let flowing = floating_velocity(start, BoatStatus::UnderFlowingWater, 0.0, 0.5, 0.04);
        assert!((flowing.y + 7.0e-4).abs() < 1.0e-9 && (flowing.x - 0.9).abs() < 1.0e-9);
        let still = floating_velocity(start, BoatStatus::UnderWater, 0.0, 0.5, 0.04);
        assert!(still.y < flowing.y && (still.x - 0.45).abs() < 1.0e-9);
        // Deep in the water the boat is lifted.
        assert!(floating_velocity(start, BoatStatus::InWater(1.0), 0.0, 0.5, 0.04).y > 0.0);
    }
}
