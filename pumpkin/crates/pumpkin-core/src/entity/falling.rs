use crossbeam::atomic::AtomicCell;
use pumpkin_data::Block;
use pumpkin_data::BlockState;
use pumpkin_data::BlockStateId;
use pumpkin_data::damage::DamageType;
use pumpkin_data::entity::EntityType;
use pumpkin_data::fluid::Fluid;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::translation;
use pumpkin_data::world::WorldEvent;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::bedrock::client::CUpdateBlock;
use pumpkin_protocol::java::client::play::CBlockUpdate;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::resource_location::ToResourceLocation;
use pumpkin_util::text::TextComponent;
use pumpkin_world::block::BlockStateCodec;
use pumpkin_world::clip::{ClipBlock, ClipContext, ClipFluid};
use pumpkin_world::world::BlockFlags;
use std::sync::atomic::{AtomicBool, AtomicI32};
use std::sync::{Arc, Mutex, atomic::Ordering};

use crate::{
    block::{
        blocks::{anvil::AnvilBlock, falling::FallingBlock},
        entities::block_entity_from_nbt,
        registry::can_replace_with_other_block,
    },
    entity::{Entity, EntityBase, living::LivingEntity, player::Player, r#type::from_type},
    plugin::api::events::entity::entity_change_block::EntityChangeBlockEvent,
    server::Server,
    world::{World, game_event::GameEventContext},
};

/// Vanilla `Entity.getAirDrag`: `0.98F`, a float, widened to double by `Vec3.scale` (the
/// vanilla positions of the vpsand duper run show it).
const AIR_DRAG: f64 = 0.980_000_019_073_486_3;
/// Vanilla `FallingBlockEntity.tick`: drop after this many ticks while outside the build height.
const TIME_OUT_OF_WORLD: i32 = 100;
/// Vanilla `FallingBlockEntity.tick`: drop after this many ticks while still falling.
const TIME_MAX: i32 = 600;
/// Vanilla `FallingBlockEntity.DEFAULT_MAX_FALL_DAMAGE`.
const DEFAULT_MAX_FALL_DAMAGE: i32 = 40;

/// Vanilla falls back to sand when `BlockState` is missing or unknown.
fn state_from_nbt(nbt: &NbtCompound) -> BlockStateId {
    nbt.get("BlockState")
        .and_then(BlockStateCodec::state_from_nbt)
        .unwrap_or(Block::SAND.default_state.id)
}

pub struct FallingEntity {
    entity: Entity,
    block_state_id: AtomicCell<BlockStateId>,
    time: AtomicI32,
    /// Vanilla `FallingBlockEntity.dropItem`.
    drop_item: AtomicBool,
    /// Vanilla `FallingBlockEntity.cancelDrop`: land as nothing, neither block nor item.
    cancel_drop: AtomicBool,
    /// Vanilla `FallingBlockEntity.hurtEntities`.
    hurt_entities: AtomicBool,
    fall_damage_per_distance: AtomicCell<f32>,
    fall_damage_max: AtomicI32,
    /// Vanilla `FallingBlockEntity.blockData`, NBT `TileEntityData`.
    block_data: Mutex<Option<NbtCompound>>,
    /// Paper `FallingBlockEntity.autoExpire`.
    auto_expire: AtomicBool,
}

impl FallingEntity {
    pub const fn new(mut entity: Entity, block_state_id: BlockStateId) -> Self {
        entity.blocks_building = true;
        Self {
            entity,
            block_state_id: AtomicCell::new(block_state_id),
            time: AtomicI32::new(0),
            drop_item: AtomicBool::new(true),
            cancel_drop: AtomicBool::new(false),
            hurt_entities: AtomicBool::new(false),
            fall_damage_per_distance: AtomicCell::new(0.0),
            fall_damage_max: AtomicI32::new(DEFAULT_MAX_FALL_DAMAGE),
            block_data: Mutex::new(None),
            auto_expire: AtomicBool::new(true),
        }
    }

    /// Vanilla `FallingBlockEntity.disableDrop`: land as nothing, neither block nor item.
    pub fn disable_drop(&self) {
        self.cancel_drop.store(true, Ordering::Relaxed);
    }

    /// Vanilla `FallingBlockEntity.setHurtsEntities`.
    pub fn set_hurts_entities(&self, damage_per_distance: f32, damage_max: i32) {
        self.hurt_entities.store(true, Ordering::Relaxed);
        self.fall_damage_per_distance.store(damage_per_distance);
        self.fall_damage_max.store(damage_max, Ordering::Relaxed);
    }

    /// Replaced the current Block and Spawns a new Falling one (synchronous)
    pub fn replace_spawn(
        world: &Arc<World>,
        position: BlockPos,
        block_state: BlockStateId,
    ) -> Option<Arc<Self>> {
        let block = Block::from_state_id(block_state);
        // Vanilla copies the state with `WATERLOGGED` cleared onto the entity.
        // `None` means the state has no water to clear.
        let falling_state = block
            .set_waterlogged(block_state, false)
            .unwrap_or(block_state);
        // Vanilla `FallingBlockEntity.fall`: leave `state.getFluidState().createLegacyBlock()`.
        let leftover = if block.is_waterlogged(block_state) {
            Block::WATER.default_state.id
        } else {
            Block::AIR.default_state.id
        };

        // `block_state` can differ from the world's (scaffolding passes its recomputed state), so the
        // write below compares against the cell as it was before the event.
        let observed = world.get_block_state_id(&position);
        let spawn_pos = position.0.to_f64().add_raw(0.5, 0.0, 0.5);
        let entity = Entity::new(world.clone(), spawn_pos, &EntityType::FALLING_BLOCK);
        if world.cancelled_by_plugin(|| {
            EntityChangeBlockEvent::new(
                world.clone(),
                entity.entity_id,
                position,
                Block::from_state_id(leftover).to_resource_location(),
            )
        }) {
            return None;
        }

        // An event handler may have run long enough for another task to change the source block.
        world.set_block_state_if(&position, leftover, BlockFlags::NOTIFY_ALL, |current| {
            current == observed
        })?;
        entity
            .data
            .store(i32::from(falling_state.as_u16()), Ordering::Relaxed);
        let falling = Arc::new(Self::new(entity, falling_state));
        world.spawn_entity(falling.clone());
        Some(falling)
    }

    /// Vanilla merges `TileEntityData` over the landed block's block entity.
    fn apply_block_data(&self, world: &Arc<World>, pos: BlockPos) {
        let block_data = self
            .block_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(data) = block_data.as_ref() else {
            return;
        };
        let Some(block_entity) = world.get_block_entity(&pos) else {
            return;
        };
        let mut merged = NbtCompound::new();
        block_entity.write_internal(&mut merged);
        for (key, value) in &data.child_tags {
            // Position and id stay those of the landed block entity.
            if !matches!(key.as_ref(), "x" | "y" | "z" | "id") {
                merged.child_tags.insert(key.clone(), value.clone());
            }
        }
        if let Some(reloaded) = block_entity_from_nbt(&merged) {
            world.add_block_entity(reloaded);
        }
    }

    fn drops_item(&self) -> bool {
        self.drop_item.load(Ordering::Relaxed)
            && self
                .entity
                .world
                .load()
                .level_info
                .load()
                .game_rules
                .entity_drops
    }

    /// Vanilla `spawnAtLocation(level, block)` with the `block` the tick started with: an anvil
    /// chipped by this tick's fall still drops as the anvil it was.
    fn drop_as_item(&self, block: &Block) {
        if self.drops_item()
            && let Some(item) = Item::from_id(block.item_id)
        {
            self.entity.spawn_at_location(ItemStack::new(1, item));
        }
    }

    fn break_and_drop(&self, pos: BlockPos, block: &Block) {
        self.entity
            .remove_with_cause(crate::entity::EntityRemoveCause::Drop);
        if self.drops_item() {
            self.on_broken_after_fall(pos);
            self.drop_as_item(block);
        }
    }

    /// Vanilla `Fallable.onBrokenAfterFall`.
    fn on_broken_after_fall(&self, pos: BlockPos) {
        let world = self.entity.world.load();
        let state_id = self.block_state_id.load();
        let block = Block::from_state_id(state_id);
        if block == &Block::SUSPICIOUS_SAND || block == &Block::SUSPICIOUS_GRAVEL {
            let bounds = self.entity.bounding_box.load();
            let center = (bounds.min + bounds.max) * 0.5;
            world.sync_world_event(
                WorldEvent::ParticlesDestroyBlock,
                BlockPos::floored(center.x, center.y, center.z),
                i32::from(state_id.as_u16()),
            );
            world.emit_game_event_with_context(
                GameEvent::BlockDestroy.name(),
                center,
                &GameEventContext {
                    source_entity: Some(self),
                },
            );
            return;
        }
        let sound = if block.has_tag(&tag::Block::MINECRAFT_ANVIL) {
            WorldEvent::SoundAnvilBroken
        } else if block == &Block::POINTED_DRIPSTONE {
            WorldEvent::SoundPointedDripstoneLand
        } else if block == &Block::SULFUR_SPIKE {
            WorldEvent::SoundSulfurSpikeLand
        } else {
            return;
        };
        if !self.entity.silent.load(Ordering::Relaxed) {
            world.sync_world_event(sound, pos, 0);
        }
    }

    /// Where a powder meets water, also when it falls through a source within one tick.
    fn water_hit(&self, world: &World, from: Vector3<f64>, pos: BlockPos) -> Option<BlockPos> {
        FallingBlock::concrete_of(Block::from_state_id(self.block_state_id.load()))?;
        let is_water = |pos: &BlockPos| world.get_fluid(pos).has_tag(&tag::Fluid::MINECRAFT_WATER);
        if self.entity.velocity.load().length_squared() > 1.0 {
            let hit = world.clip(&ClipContext::new(
                from,
                self.entity.pos.load(),
                ClipBlock::Collider,
                ClipFluid::SourceOnly,
            ));
            if !hit.is_miss && is_water(&hit.block_pos) {
                return Some(hit.block_pos);
            }
        }
        is_water(&pos).then_some(pos)
    }

    /// `start_block`: vanilla's `block`, read before this tick's move. Returns whether the
    /// entity ended here (vanilla `discard`: placed, broken, dropped or cancelled).
    fn land(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        stuck_in_water: bool,
        start_block: &Block,
    ) -> bool {
        let entity = &self.entity;
        let (current_block, current_state) = world.get_block_and_state(&pos);
        entity
            .velocity
            .store(entity.velocity.load().multiply(0.7, -0.5, 0.7));
        if current_block == &Block::MOVING_PISTON {
            return false;
        }
        if self.cancel_drop.load(Ordering::Relaxed) {
            entity.remove_with_cause(crate::entity::EntityRemoveCause::Despawn);
            self.on_broken_after_fall(pos);
            return true;
        }
        let mut state_id = self.block_state_id.load();
        let block = Block::from_state_id(state_id);
        let (below_block, below_state) = world.get_block_and_state(&pos.down());
        let would_continue_falling =
            FallingBlock::can_fall_through(below_state, below_block) && !stuck_in_water;
        let would_survive = !would_continue_falling
            && world.block_registry.can_place_at(
                None,
                Some(&**world),
                &**world,
                None,
                block,
                state_id.to_state(),
                &pos,
                None,
                None,
            );
        if !can_replace_with_other_block(current_block, current_state) || !would_survive {
            self.break_and_drop(pos, start_block);
            return true;
        }

        let hardens_to = FallingBlock::concrete_of(block)
            .filter(|_| FallingBlock::should_solidify(&**world, &pos));
        if world.get_fluid(&pos).id == Fluid::WATER.id
            && let Some(waterlogged) = block.set_waterlogged(state_id, true)
        {
            state_id = waterlogged;
            self.block_state_id.store(state_id);
        }
        if world.cancelled_by_plugin(|| {
            EntityChangeBlockEvent::to_state(world.clone(), entity.entity_id, pos, state_id)
        }) {
            // As in Paper the block is lost, not dropped.
            entity.remove_with_cause(crate::entity::EntityRemoveCause::Despawn);
            return true;
        }
        // Vanilla drops the block when `setBlock` refuses; here also when the cell changed under the event.
        // Without drops vanilla leaves the entity as it is (it tries again next tick).
        if world
            .set_block_state_if(&pos, state_id, BlockFlags::NOTIFY_ALL, |now| {
                now == current_state.id
            })
            .is_none()
        {
            if self.drops_item() {
                self.break_and_drop(pos, start_block);
                return true;
            }
            return false;
        }
        // block updates to watchers before the despawn, else a invisible block gap until the tick flush.
        let placed = world.get_block_state_id(&pos);
        world.send_to_tracking_players_editioned(
            entity,
            &CBlockUpdate::new(pos, i32::from(placed.as_u16()).into()),
            &CUpdateBlock::new(pos, BlockState::to_be_network_id(placed)),
        );
        entity.remove_with_cause(crate::entity::EntityRemoveCause::Despawn);
        if let Some(concrete) = hardens_to {
            world.form_block(&pos, concrete.default_state.id, BlockFlags::NOTIFY_ALL);
        } else if block.has_tag(&tag::Block::MINECRAFT_ANVIL)
            && !entity.silent.load(Ordering::Relaxed)
        {
            world.sync_world_event(WorldEvent::SoundAnvilLand, pos, 0);
        }
        self.apply_block_data(world, pos);
        true
    }
}

impl EntityBase for FallingEntity {
    fn get_type_name(&self) -> TextComponent {
        let block = Block::from_state_id(self.block_state_id.load());
        let name = format!("block.minecraft.{}", block.name);
        TextComponent::translate(
            translation::java::ENTITY_MINECRAFT_FALLING_BLOCK_TYPE,
            [TextComponent::translate(name, [])],
        )
    }

    fn can_hit(&self) -> bool {
        !self.get_entity().is_removed()
    }

    fn tick(&self, caller: &dyn EntityBase, _server: &Server) {
        let entity = &self.entity;
        if self.block_state_id.load() == BlockStateId::AIR {
            entity.remove_with_cause(crate::entity::EntityRemoveCause::Despawn);
            return;
        }
        // Vanilla `Block block = this.blockState.getBlock()` before the move.
        let start_block = Block::from_state_id(self.block_state_id.load());
        // `Time` comes from NBT; wraps like vanilla's `time++` instead of overflowing.
        let time = self.time.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let mut velo = entity.velocity.load();
        // Vanilla `applyGravity`: `getGravity()` is 0 with `NoGravity`.
        if !entity.has_no_gravity() {
            velo.y -= self.get_gravity();
        }

        entity.velocity.store(velo);

        let start = entity.pos.load();
        entity.move_entity(caller, velo);
        // Vanilla `applyEffectsFromBlocks` along the move, not only at its end.
        entity.tick_block_collisions_swept(caller, start);
        // Vanilla `teleport` -> `teleportCrossDimension`: the copy travels on and the original is
        // removed; `forceTickAfterTeleportToDuplicate` lets it still land (or time out) when the
        // trip left or entered the End, which is the gravity block duper.
        let trip = entity.tick_portal(caller);
        if trip.is_some() {
            entity.remove();
        }
        let duplicates = trip.as_ref().is_some_and(|trip| trip.from_or_to_end);
        let world = entity.world.load_full();
        let mut ended = false;
        if entity.is_alive() || duplicates {
            let pos = entity.block_pos.load();
            let water = self.water_hit(&world, start, pos);
            if entity.on_ground.load(Ordering::Relaxed) || water.is_some() {
                ended = self.land(&world, water.unwrap_or(pos), water.is_some(), start_block);
            } else if self.auto_expire.load(Ordering::Relaxed) {
                let out_of_world = pos.0.y <= world.get_bottom_y() || pos.0.y > world.get_top_y();
                if (time > TIME_OUT_OF_WORLD && out_of_world) || time > TIME_MAX {
                    self.drop_as_item(start_block);
                    entity.remove_with_cause(crate::entity::EntityRemoveCause::Drop);
                    ended = true;
                }
            }
        }

        let velocity = entity
            .velocity
            .load()
            .multiply(AIR_DRAG, AIR_DRAG, AIR_DRAG);
        entity.velocity.store(velocity);
        // A copy whose trip is still open learns the original's fate (refused trip: one sand).
        if let Some(trip) = trip {
            trip.finish(duplicates && ended, velocity);
        }
    }

    /// Vanilla `Entity.teleport` to another level works on a copy.
    fn portal_copy(&self) -> Option<Arc<dyn EntityBase>> {
        let world = self.entity.world.load_full();
        let copy = from_type(
            &EntityType::FALLING_BLOCK,
            self.entity.pos.load(),
            &world,
            self.entity.entity_uuid,
        );
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        copy.read_nbt_non_mut(&nbt);
        Some(copy)
    }

    fn cause_fall_damage(
        &self,
        caller: &dyn EntityBase,
        fall_distance: f64,
        _damage_modifier: f32,
    ) -> bool {
        if !self.hurt_entities.load(Ordering::Relaxed) {
            return false;
        }
        let fall_distance = (fall_distance - 1.0).ceil() as i32;
        if fall_distance < 0 {
            return false;
        }
        let state_id = self.block_state_id.load();
        let block = Block::from_state_id(state_id);
        let is_anvil = block.has_tag(&tag::Block::MINECRAFT_ANVIL);
        let damage_type = if is_anvil {
            DamageType::FALLING_ANVIL
        } else if block.has_tag(&tag::Block::MINECRAFT_SPELEOTHEMS) {
            DamageType::FALLING_STALACTITE
        } else {
            DamageType::FALLING_BLOCK
        };
        let damage = (fall_distance as f32 * self.fall_damage_per_distance.load())
            .floor()
            .min(self.fall_damage_max.load(Ordering::Relaxed) as f32);
        let world = self.entity.world.load_full();
        for target in world.get_all_at_box(&self.entity.bounding_box.load()) {
            let hurts = target
                .get_living_entity()
                .is_some_and(LivingEntity::is_alive)
                && !target.is_spectator()
                && !target.get_player().is_some_and(Player::is_creative);
            if hurts {
                target.damage_with_context(
                    target.as_ref(),
                    damage,
                    damage_type,
                    None,
                    Some(caller),
                    Some(caller),
                );
            }
        }
        if is_anvil && damage > 0.0 && rand::random::<f32>() < 0.05 + fall_distance as f32 * 0.05 {
            match AnvilBlock::damage(state_id) {
                Some(damaged) => self.block_state_id.store(damaged),
                None => self.disable_drop(),
            }
        }
        false
    }

    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put(
            "BlockState",
            BlockStateCodec::state_to_nbt(self.block_state_id.load()),
        );
        nbt.put_int("Time", self.time.load(Ordering::Relaxed));
        nbt.put_bool("DropItem", self.drop_item.load(Ordering::Relaxed));
        nbt.put_bool("CancelDrop", self.cancel_drop.load(Ordering::Relaxed));
        nbt.put_bool("HurtEntities", self.hurt_entities.load(Ordering::Relaxed));
        nbt.put_float("FallHurtAmount", self.fall_damage_per_distance.load());
        nbt.put_int("FallHurtMax", self.fall_damage_max.load(Ordering::Relaxed));
        if !self.auto_expire.load(Ordering::Relaxed) {
            nbt.put_bool("Paper.AutoExpire", false);
        }
        if let Some(data) = self
            .block_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            nbt.put_compound("TileEntityData", data.clone());
        }
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        let state_id = state_from_nbt(nbt);
        self.block_state_id.store(state_id);
        self.entity
            .data
            .store(i32::from(state_id.as_u16()), Ordering::Relaxed);
        self.time
            .store(nbt.get_numeric_int("Time").unwrap_or(0), Ordering::Relaxed);
        self.drop_item
            .store(nbt.get_bool("DropItem").unwrap_or(true), Ordering::Relaxed);
        self.cancel_drop.store(
            nbt.get_bool("CancelDrop").unwrap_or(false),
            Ordering::Relaxed,
        );
        let default_hurt_entities =
            Block::from_state_id(state_id).has_tag(&tag::Block::MINECRAFT_ANVIL);
        self.hurt_entities.store(
            nbt.get_bool("HurtEntities")
                .unwrap_or(default_hurt_entities),
            Ordering::Relaxed,
        );
        self.fall_damage_per_distance
            .store(nbt.get_float("FallHurtAmount").unwrap_or(0.0));
        self.fall_damage_max.store(
            nbt.get_numeric_int("FallHurtMax")
                .unwrap_or(DEFAULT_MAX_FALL_DAMAGE),
            Ordering::Relaxed,
        );
        self.auto_expire.store(
            nbt.get_bool("Paper.AutoExpire").unwrap_or(true),
            Ordering::Relaxed,
        );
        *self
            .block_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            nbt.get_compound("TileEntityData").cloned();
    }

    fn init_data_tracker(&self) {
        self.entity.set_synced_data(
            pumpkin_data::tracked_data::falling_block::START_POS,
            self.entity.block_pos.load(),
        );
    }

    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }
    fn damage(&self, _caller: &dyn EntityBase, _amount: f32, _damage_type: DamageType) -> bool {
        false
    }

    fn get_gravity(&self) -> f64 {
        0.04
    }

    fn entity_bedrock_spawn_metadata(
        &self,
    ) -> Option<pumpkin_protocol::bedrock::client::set_actor_data::SyncedActorDataList> {
        let mut meta =
            pumpkin_protocol::bedrock::client::set_actor_data::SyncedActorDataList::new();
        let runtime_id = BlockState::to_be_network_id(self.block_state_id.load());
        meta.set(
            pumpkin_protocol::bedrock::client::set_actor_data::entity_data_key::VARIANT,
            pumpkin_protocol::bedrock::client::set_actor_data::MetadataValue::Int(
                runtime_id as i32,
            ),
        );
        Some(meta)
    }

    fn bedrock_y_offset(&self) -> f64 {
        0.49
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::{BlockStateCodec, state_from_nbt};
    use pumpkin_data::Block;
    use pumpkin_data::block_properties::Facing;
    use pumpkin_nbt::compound::NbtCompound;

    fn wrapped(state: pumpkin_data::BlockStateId) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        nbt.put("BlockState", BlockStateCodec::state_to_nbt(state));
        nbt
    }

    #[test]
    fn plain_state_round_trips() {
        let state = Block::GRAVEL.default_state.id;
        assert_eq!(state_from_nbt(&wrapped(state)), state);
    }

    #[test]
    fn state_with_properties_round_trips() {
        let state = Block::REPEATER
            .from_properties(&[pumpkin_data::Property::Facing(Facing::South)])
            .to_state_id(&Block::REPEATER);
        assert_eq!(state_from_nbt(&wrapped(state)), state);
    }

    #[test]
    fn missing_or_unknown_state_is_sand() {
        assert_eq!(
            state_from_nbt(&NbtCompound::new()),
            Block::SAND.default_state.id
        );

        let mut unknown = NbtCompound::new();
        let mut entry = NbtCompound::new();
        entry.put_string("id", "minecraft:not_a_block".to_string());
        unknown.put_compound("BlockState", entry);
        assert_eq!(state_from_nbt(&unknown), Block::SAND.default_state.id);
    }
}
