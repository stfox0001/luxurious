use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{Block, BlockId, BlockState};

use pumpkin_data::BlockStateId;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::random::{RandomGenerator, get_seed, xoroshiro128::Xoroshiro};

use crate::block::entities::piston::PistonBlockEntity;
use crate::entity::experience_orb::ExperienceOrbEntity;
use crate::entity::player::Player;
use crate::world::World;
use crate::world::loot::LootContextParameters;
use rustc_hash::FxHashSet;
use std::{collections::VecDeque, sync::Arc};

pub mod accurate_placement;
pub mod blocks;
pub mod entities;
pub mod fluid;
pub mod registry;
pub mod viewer;

use crate::block::registry::BlockActionResult;
use crate::entity::EntityBase;
use crate::server::Server;
use pumpkin_data::BlockDirection;
use pumpkin_data::block_rotation::{Mirror, Rotation};
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_inventory::screen_handler::ScreenHandlerFactory;
use pumpkin_protocol::java::server::play::SUseItemOn;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::{BlockAccessor, BlockFlags};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathComputationType {
    Land,
    Water,
    Air,
}

pub trait BlockMetadata {
    fn ids() -> Box<[BlockId]>;
}

pub trait FluidMetadata {
    fn ids() -> Box<[u16]>;
}

pub(crate) fn stop_vertical_movement_after_fall(entity: &dyn EntityBase) {
    let entity = entity.get_entity();
    let mut velocity = entity.velocity.load();
    velocity.y = 0.0;
    entity.velocity.store(velocity);
}

pub(crate) fn bounce_entity_after_fall(entity: &dyn EntityBase, bounce_multiplier: f64) {
    let base_entity = entity.get_entity();
    let mut velocity = base_entity.velocity.load();

    if base_entity.is_sneaking() {
        velocity.y = 0.0;
    } else if velocity.y < 0.0 {
        let entity_factor = if entity.get_living_entity().is_some() {
            1.0
        } else {
            0.8
        };
        velocity.y = -velocity.y * bounce_multiplier * entity_factor;
    }

    base_entity.velocity.store(velocity);
}

pub trait BlockBehaviour: Send + Sync {
    fn is_valid_bonemeal_target(&self, _args: BonemealArgs<'_>) -> bool {
        false
    }

    fn is_bonemeal_success(&self, _args: BonemealArgs<'_>) -> bool {
        true
    }

    fn perform_bonemeal(&self, _args: BonemealArgs<'_>) {}

    fn normal_use(&self, _args: NormalUseArgs<'_>) -> BlockActionResult {
        BlockActionResult::Pass
    }

    fn get_screen_handler_factory(
        &self,
        _args: GetScreenHandlerFactoryArgs<'_>,
    ) -> Option<Box<dyn ScreenHandlerFactory>> {
        None
    }

    fn use_with_item(&self, _args: UseWithItemArgs<'_>) -> BlockActionResult {
        BlockActionResult::PassToDefaultBlockAction
    }

    fn on_entity_collision(&self, _args: OnEntityCollisionArgs<'_>) {}

    fn on_projectile_hit(&self, _args: OnProjectileHitArgs<'_>) {}

    /// Called when an entity is standing on / walking over the top face of this block.
    fn on_entity_step(&self, _args: OnEntityStepArgs<'_>) {}

    fn should_drop_items_on_explosion(&self) -> bool {
        true
    }

    fn explode(&self, _args: ExplodeArgs<'_>) {}

    /// Handles the block event, which is an event specific to a block with an integer ID and data.
    ///
    /// returns whether the event was handled successfully
    fn on_synced_block_event(&self, _args: OnSyncedBlockEventArgs<'_>) -> bool {
        false
    }

    /// getPlacementState in source code
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        args.block.default_state.id
    }

    fn random_tick(&self, _args: RandomTickArgs<'_>) {}

    fn can_place_at(&self, _args: CanPlaceAtArgs<'_>) -> bool {
        true
    }

    fn can_update_at(&self, _args: CanUpdateAtArgs<'_>) -> bool {
        false
    }

    /// onBlockAdded in source code
    fn placed(&self, _args: PlacedArgs<'_>) {}

    /// Whether [`Self::placed`] also runs when only the state of the block changes. Vanilla runs
    /// `onPlace` for every state change and most blocks return early for the same block.
    fn placed_on_state_change(&self) -> bool {
        false
    }

    fn player_placed(&self, _args: PlayerPlacedArgs<'_>) {}

    fn on_landed_upon(&self, args: OnLandedUponArgs<'_>) {
        let reduced_fall_distance =
            args.fall_distance * f64::from(1.0 - args.block.fall_distance_reduction);
        args.entity
            .cause_fall_damage(args.entity, reduced_fall_distance, 1.0);
    }

    fn update_entity_movement_after_fall_on(&self, args: UpdateEntityMovementAfterFallOnArgs<'_>) {
        if args.block.bounce_restitution > 0.0 {
            bounce_entity_after_fall(args.entity, f64::from(args.block.bounce_restitution));
        } else {
            stop_vertical_movement_after_fall(args.entity);
        }
    }

    /// Called when a player starts digging this block, except in creative.
    fn attack(&self, _args: AttackArgs<'_>) {}

    fn broken(&self, _args: BrokenArgs<'_>) {}

    fn on_neighbor_update(&self, _args: OnNeighborUpdateArgs<'_>) {}

    /// Called if a block state is replaced or it replaces another state
    fn prepare(&self, _args: PrepareArgs<'_>) {}

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        args.state_id
    }

    fn on_scheduled_tick(&self, _args: OnScheduledTickArgs<'_>) {}

    fn on_state_replaced(&self, _args: OnStateReplacedArgs<'_>) {}

    // --- Redstone/Comparator Methods ---

    /// Sides where redstone connects to
    fn emits_redstone_power(&self, _args: EmitsRedstonePowerArgs<'_>) -> bool {
        false
    }

    /// Weak redstone power, aka. block that should be powered needs to be directly next to the source block
    fn get_weak_redstone_power(&self, _args: GetRedstonePowerArgs<'_>) -> u8 {
        0
    }

    /// Strong redstone power. this can power a block that then gives power
    fn get_strong_redstone_power(&self, _args: GetRedstonePowerArgs<'_>) -> u8 {
        0
    }

    fn get_comparator_output(&self, _args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        None
    }

    fn get_inside_collision_shape(&self, _args: GetInsideCollisionShapeArgs<'_>) -> BoundingBox {
        BoundingBox::full_block()
    }

    fn mirror(&self, block: &Block, state_id: BlockStateId, mirror: Mirror) -> &'static BlockState {
        block.mirror(state_id, mirror)
    }

    fn rotate(
        &self,
        block: &Block,
        state_id: BlockStateId,
        rotation: Rotation,
    ) -> &'static BlockState {
        block.rotate(state_id, rotation)
    }

    fn is_pathfindable(&self, state: &BlockState, computation_type: PathComputationType) -> bool {
        match computation_type {
            PathComputationType::Water => pumpkin_data::fluid::Fluid::of_block_state(state.id)
                .has_tag(&tag::Fluid::MINECRAFT_WATER),
            PathComputationType::Land | PathComputationType::Air => !state.is_full_cube(),
        }
    }
}

#[derive(Clone, Copy)]
pub struct BonemealArgs<'a> {
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub position: &'a BlockPos,
    pub state_id: BlockStateId,
}

pub struct NormalUseArgs<'a> {
    pub server: &'a Server,
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub position: &'a BlockPos,
    pub player: &'a Arc<Player>,
    pub hit: &'a BlockHitResult<'a>,
}

#[derive(Clone, Copy)]
pub struct GetScreenHandlerFactoryArgs<'a> {
    pub server: &'a Server,
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub position: &'a BlockPos,
    pub player: &'a Arc<Player>,
}

pub struct UseWithItemArgs<'a> {
    pub server: &'a Server,
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub position: &'a BlockPos,
    pub player: &'a Arc<Player>,
    pub hit: &'a BlockHitResult<'a>,
    pub item_stack: &'a mut ItemStack,
    pub equipment_slot: &'a EquipmentSlot,
}

pub struct BlockHitResult<'a> {
    pub face: &'a BlockDirection,
    pub cursor_pos: &'a Vector3<f32>,
}

impl BlockHitResult<'_> {
    /// Vanilla `SelectableSlotContainer.getHitSlot`.
    #[must_use]
    pub fn get_hit_slot(
        &self,
        block_facing: pumpkin_data::block_properties::HorizontalFacing,
        rows: usize,
        columns: usize,
    ) -> Option<usize> {
        use pumpkin_data::block_properties::HorizontalFacing;

        let hit_direction = self.face.to_horizontal_facing()?;
        if block_facing != hit_direction {
            return None;
        }
        let (rel_x, rel_y) = match hit_direction {
            HorizontalFacing::North => (1.0 - self.cursor_pos.x, self.cursor_pos.y),
            HorizontalFacing::South => (self.cursor_pos.x, self.cursor_pos.y),
            HorizontalFacing::West => (self.cursor_pos.z, self.cursor_pos.y),
            HorizontalFacing::East => (1.0 - self.cursor_pos.z, self.cursor_pos.y),
        };
        let row = Self::selectable_slot_section(1.0 - rel_y, rows);
        let column = Self::selectable_slot_section(rel_x, columns);
        Some(column + row * columns)
    }

    fn selectable_slot_section(relative_coordinate: f32, max_sections: usize) -> usize {
        let targeted_pixel = relative_coordinate * 16.0;
        let section_size = 16.0 / (max_sections as f32);
        ((targeted_pixel / section_size).floor() as isize).clamp(0, max_sections as isize - 1)
            as usize
    }
}

pub struct OnEntityCollisionArgs<'a> {
    pub server: &'a Server,
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub state: &'a BlockState,
    pub position: &'a BlockPos,
    pub entity: &'a dyn EntityBase,
}

pub struct OnProjectileHitArgs<'a> {
    pub server: &'a Server,
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub state: &'a BlockState,
    pub position: &'a BlockPos,
    pub projectile: &'a dyn EntityBase,
    pub hit_pos: &'a Vector3<f64>,
    pub face: BlockDirection,
}

pub struct OnEntityStepArgs<'a> {
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub state: &'a BlockState,
    pub position: &'a BlockPos,
    pub entity: &'a dyn EntityBase,
    pub below_supporting_block: bool,
}

pub struct ExplodeArgs<'a> {
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub position: &'a BlockPos,
    pub explosion: &'a crate::world::Explosion<'a>,
}

pub struct OnSyncedBlockEventArgs<'a> {
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub position: &'a BlockPos,
    pub r#type: u8,
    pub data: u8,
}

pub struct OnPlaceArgs<'a> {
    pub server: &'a Server,
    pub world: &'a World,
    pub block: &'a Block,
    pub position: &'a BlockPos,
    pub direction: BlockDirection,
    pub player: &'a Player,
    pub replacing: BlockIsReplacing,
    pub use_item_on: &'a SUseItemOn,
}

pub struct RandomTickArgs<'a> {
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub position: &'a BlockPos,
}

pub struct CanPlaceAtArgs<'a> {
    pub server: Option<&'a Server>,
    pub world: Option<&'a World>,
    pub block_accessor: &'a dyn BlockAccessor,
    pub block: &'a Block,
    pub state: &'a BlockState,
    pub position: &'a BlockPos,
    pub direction: Option<BlockDirection>,
    pub player: Option<&'a Player>,
    pub use_item_on: Option<&'a SUseItemOn>,
}

pub struct CanUpdateAtArgs<'a> {
    pub world: &'a World,
    pub block: &'a Block,
    pub state_id: BlockStateId,
    pub position: &'a BlockPos,
    pub direction: BlockDirection,
    pub player: &'a Player,
    pub use_item_on: &'a SUseItemOn,
}

pub struct PlacedArgs<'a> {
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub state_id: BlockStateId,
    pub old_state_id: BlockStateId,
    pub position: &'a BlockPos,
    pub notify: bool,
}

pub struct PlayerPlacedArgs<'a> {
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub state_id: BlockStateId,
    pub position: &'a BlockPos,
    pub direction: BlockDirection,
    pub player: &'a Player,
}

pub struct OnLandedUponArgs<'a> {
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub fall_distance: f64,
    pub entity: &'a dyn EntityBase,
}

pub struct UpdateEntityMovementAfterFallOnArgs<'a> {
    pub block: &'a Block,
    pub entity: &'a dyn EntityBase,
}

pub struct AttackArgs<'a> {
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub state: &'a BlockState,
    pub position: &'a BlockPos,
    pub player: &'a Arc<Player>,
}

pub struct BrokenArgs<'a> {
    pub block: &'a Block,
    pub player: &'a Arc<Player>,
    pub position: &'a BlockPos,
    pub server: &'a Server,
    pub world: &'a Arc<World>,
    pub state: &'a BlockState,
}

pub struct OnNeighborUpdateArgs<'a> {
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    /// The state vanilla's `neighborChanged` gets: the block's state when the update runs, or
    /// for a `FullNeighborUpdate` (comparator output-signal updates) the state captured when
    /// it was submitted.
    pub state_id: BlockStateId,
    pub position: &'a BlockPos,
    pub source_block: &'a Block,
    pub notify: bool,
}

pub struct PrepareArgs<'a> {
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub state_id: BlockStateId,
    pub position: &'a BlockPos,
    pub flags: BlockFlags,
}

pub struct GetStateForNeighborUpdateArgs<'a> {
    pub world: &'a World,
    pub block: &'a Block,
    pub state_id: BlockStateId,
    pub position: &'a BlockPos,
    pub direction: BlockDirection,
    pub neighbor_position: &'a BlockPos,
    pub neighbor_state_id: BlockStateId,
}

pub struct OnScheduledTickArgs<'a> {
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub position: &'a BlockPos,
}

pub struct OnStateReplacedArgs<'a> {
    pub world: &'a Arc<World>,
    pub block: &'a Block,
    pub old_state_id: BlockStateId,
    pub position: &'a BlockPos,
    pub moved: bool,
    /// The flags of the change that removed the block.
    pub flags: BlockFlags,
}

pub struct EmitsRedstonePowerArgs<'a> {
    pub block: &'a Block,
    pub state: &'a BlockState,
    pub direction: BlockDirection,
}

pub struct GetRedstonePowerArgs<'a> {
    pub world: &'a World,
    pub block: &'a Block,
    pub state: &'a BlockState,
    pub position: &'a BlockPos,
    pub direction: BlockDirection,
}

pub struct GetComparatorOutputArgs<'a> {
    pub world: &'a World,
    pub block: &'a Block,
    pub state: &'a BlockState,
    pub position: &'a BlockPos,
    /// Face of this block that the reading comparator sits against.
    pub direction: BlockDirection,
}

pub struct GetInsideCollisionShapeArgs<'a> {
    pub world: &'a World,
    pub block: &'a Block,
    pub state: &'a BlockState,
    pub position: &'a BlockPos,
}

/// Vanilla `BlockEventData`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockEvent {
    pub pos: BlockPos,
    pub block: BlockId,
    pub r#type: u8,
    pub data: u8,
}

/// Block events in the order they were added. An event that still waits is not added again.
#[derive(Default)]
pub struct BlockEventQueue {
    events: VecDeque<BlockEvent>,
    waiting: FxHashSet<BlockEvent>,
}

impl BlockEventQueue {
    pub fn push(&mut self, event: BlockEvent) {
        if self.waiting.insert(event) {
            self.events.push_back(event);
        }
    }

    pub fn retain(&mut self, keep: impl Fn(&BlockEvent) -> bool) {
        self.events.retain(&keep);
        self.waiting.retain(keep);
    }

    pub fn pop(&mut self) -> Option<BlockEvent> {
        let event = self.events.pop_front()?;
        self.waiting.remove(&event);
        Some(event)
    }

    /// True when no event waits.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

/// Vanilla `Block.pushEntitiesUp`: lifts the entities that the higher `new_state` would swallow.
pub fn push_entities_up(
    world: &Arc<World>,
    old_state_id: BlockStateId,
    new_state_id: BlockStateId,
    pos: &BlockPos,
) {
    let old: Vec<BoundingBox> = BlockState::from_id(old_state_id)
        .get_block_collision_shapes_at(pos)
        .collect();
    let new: Vec<BoundingBox> = BlockState::from_id(new_state_id)
        .get_block_collision_shapes_at(pos)
        .collect();
    let base = pos.0.to_f64();
    // `joinUnoptimized(old, new, ONLY_SECOND).move(pos)`: what the new shape covers and the old
    // one does not.
    let grown: Vec<BoundingBox> = shape_difference(&new, &old)
        .into_iter()
        .map(|cell| {
            BoundingBox::new(
                base.add_raw(cell.min.x, cell.min.y, cell.min.z),
                base.add_raw(cell.max.x, cell.max.y, cell.max.z),
            )
        })
        .collect();
    let Some(bounds) = grown.iter().copied().reduce(|a, b| a.minmax(&b)) else {
        return;
    };
    // `level.getEntities(null, offsetShape.bounds())`: one walk over the whole shape's bounds
    // (`NO_SPECTATORS`, the 2-argument `getEntities`; dragon parts included), each entity
    // lifted once by `1 + Shapes.collide(Y, box.move(0, 1, 0), offsetShape, -1)`.
    for entity in world.get_entities_and_parts(None, &bounds, |entity| !entity.is_spectator()) {
        let base_entity = entity.get_entity();
        let raised = base_entity
            .bounding_box
            .load()
            .shift(Vector3::new(0.0, 1.0, 0.0));
        let offset = collide_down(&raised, &grown, -1.0);
        let at = base_entity.pos.load();
        entity.teleport(
            Vector3::new(at.x, at.y + 1.0 + offset, at.z),
            None,
            None,
            world.clone(),
        );
    }
}

/// Vanilla `Shapes.joinUnoptimized(old, new, BooleanOp.ONLY_SECOND)` as boxes: the cells of the
/// grid of every box edge that a box of `new` covers and no box of `old` does.
pub(crate) fn shape_difference(new: &[BoundingBox], old: &[BoundingBox]) -> Vec<BoundingBox> {
    let edges = |axis: fn(&Vector3<f64>) -> f64| {
        let mut edges: Vec<f64> = new
            .iter()
            .chain(old)
            .flat_map(|shape| [axis(&shape.min), axis(&shape.max)])
            .collect();
        edges.sort_by(f64::total_cmp);
        edges.dedup();
        edges
    };
    let (xs, ys, zs) = (edges(|v| v.x), edges(|v| v.y), edges(|v| v.z));
    let covers = |shapes: &[BoundingBox], point: Vector3<f64>| {
        shapes.iter().any(|shape| {
            shape.min.x < point.x
                && point.x < shape.max.x
                && shape.min.y < point.y
                && point.y < shape.max.y
                && shape.min.z < point.z
                && point.z < shape.max.z
        })
    };
    let mut cells = Vec::new();
    for x in xs.windows(2) {
        for y in ys.windows(2) {
            for z in zs.windows(2) {
                let middle = Vector3::new(
                    f64::midpoint(x[0], x[1]),
                    f64::midpoint(y[0], y[1]),
                    f64::midpoint(z[0], z[1]),
                );
                if covers(new, middle) && !covers(old, middle) {
                    cells.push(BoundingBox::new(
                        Vector3::new(x[0], y[0], z[0]),
                        Vector3::new(x[1], y[1], z[1]),
                    ));
                }
            }
        }
    }
    cells
}

/// Vanilla `Shapes.collide(Axis.Y, moving, shapes, distance)` for a downward `distance`: how far
/// `moving` can go down before it lands on one of `shapes`.
pub(crate) fn collide_down(moving: &BoundingBox, shapes: &[BoundingBox], mut distance: f64) -> f64 {
    const EPSILON: f64 = 1.0e-7;
    for shape in shapes {
        if distance.abs() < EPSILON {
            return 0.0;
        }
        // `VoxelShape.collide` only meets boxes that overlap on the other two axes.
        if shape.max.x - EPSILON <= moving.min.x
            || shape.min.x + EPSILON >= moving.max.x
            || shape.max.z - EPSILON <= moving.min.z
            || shape.min.z + EPSILON >= moving.max.z
        {
            continue;
        }
        if shape.max.y - EPSILON <= moving.min.y {
            distance = distance.max(shape.max.y - moving.min.y);
        }
    }
    if distance.abs() < EPSILON {
        0.0
    } else {
        distance
    }
}

/// Rolls the block's loot table without spawning anything.
pub fn collect_loot(
    world: &Arc<World>,
    block: &Block,
    pos: &BlockPos,
    params: &LootContextParameters,
) -> Vec<ItemStack> {
    if !world.level_info.load().game_rules.block_drops {
        return Vec::new();
    }
    if block == &Block::MOVING_PISTON {
        let Some(moved) = world.get_block_entity(pos).and_then(|entity| {
            let entity = entity.as_any().downcast_ref::<PistonBlockEntity>()?;
            let moved = entity.pushed_block_state;
            (Block::from_state_id(moved.id) != block).then_some(moved)
        }) else {
            return Vec::new();
        };
        let params = LootContextParameters {
            block_state: Some(moved),
            ..params.clone()
        };
        return collect_loot(world, Block::from_state_id(moved.id), pos, &params);
    }
    let Some(loot_table) = block.loot_table.and_then(|key| world.get_loot_table(key)) else {
        return Vec::new();
    };
    // TODO: vanilla rolls from the loot table's `random_sequence`, which is seeded per world.
    let seed: i64 = rand::random();
    let params = LootContextParameters {
        world: Some(world),
        tool: Some(
            params
                .tool
                .clone()
                .unwrap_or_else(|| ItemStack::EMPTY.clone()),
        ),
        ..params.clone()
    };
    let mut items = crate::world::loot::generate_loot_from_handle(&loot_table, seed, &params);
    if items.is_empty() {
        return items;
    }
    if let Some(block_entity) = world.get_block_entity(pos) {
        for stack in &mut items {
            if Block::from_item_id(stack.item.id) == Some(block) {
                block_entity.collect_item_components(stack);
            }
        }
    }
    items
}

pub fn drop_loot(
    world: &Arc<World>,
    block: &Block,
    pos: &BlockPos,
    experience: bool,
    params: &LootContextParameters,
) {
    for stack in collect_loot(world, block, pos, params) {
        world.drop_stack(pos, stack);
    }

    if experience && world.level_info.load().game_rules.block_drops {
        let amount = block_experience(block, params.tool.as_ref());
        if amount > 0 {
            ExperienceOrbEntity::spawn(world, pos.to_centered_f64(), amount);
        }
    }
}

/// Paper's `Block.getExpDrop`.
#[must_use]
pub fn block_experience(block: &Block, tool: Option<&ItemStack>) -> u32 {
    if block == &Block::SPAWNER {
        return 15 + rand::random_range(0..15) + rand::random_range(0..15);
    }
    let Some(experience) = &block.experience else {
        return 0;
    };
    if tool
        .is_some_and(|tool| tool.get_enchantment_level(&pumpkin_data::Enchantment::SILK_TOUCH) > 0)
    {
        return 0;
    }
    let mut random = RandomGenerator::Xoroshiro(Xoroshiro::from_seed(get_seed()));
    u32::try_from(experience.experience.get(&mut random)).unwrap_or(0)
}

pub fn calc_block_breaking(player: &Player, state: &BlockState, block: &'static Block) -> f32 {
    let hardness = state.hardness;
    #[expect(clippy::float_cmp)]
    if hardness == -1.0 {
        // unbreakable
        return 0.0;
    }
    let i = if player.can_harvest(state, block) {
        30.0
    } else {
        100.0
    };

    player.get_mining_speed(block) / hardness / i
}

#[derive(PartialEq, Eq, Debug)]
pub enum BlockIsReplacing {
    Itself(BlockStateId),
    Water(u8),
    Other,
    None,
}

impl BlockIsReplacing {
    #[must_use]
    /// Returns true if the block was a water source block.
    pub const fn water_source(&self) -> bool {
        match self {
            // Level 0 means the water is a source block
            Self::Water(level) => *level == 0,
            _ => false,
        }
    }
}

/// Vanilla `Block.isExceptionForConnection`.
#[must_use]
pub fn is_exception_for_connection(block: &Block) -> bool {
    block.has_tag(&tag::Block::MINECRAFT_LEAVES)
        || block == &Block::BARRIER
        || block == &Block::CARVED_PUMPKIN
        || block == &Block::JACK_O_LANTERN
        || block == &Block::MELON
        || block == &Block::PUMPKIN
        || block.has_tag(&tag::Block::MINECRAFT_SHULKER_BOXES)
}

/// Vanilla `Block.canSupportCenter`.
#[must_use]
pub fn can_support_center(
    block_accessor: &dyn BlockAccessor,
    pos: &BlockPos,
    direction: BlockDirection,
) -> bool {
    let block = block_accessor.get_block(pos);
    if direction == BlockDirection::Down
        && block.has_tag(&tag::Block::MINECRAFT_UNSTABLE_BOTTOM_CENTER)
    {
        return false;
    }
    block_accessor.is_center_sturdy_at(pos, direction)
}

/// Vanilla `AbstractContainerMenu.getRedstoneSignalFromBlockEntity`: read a block
/// entity's own inventory as a comparator would.
#[must_use]
pub fn container_comparator_output(args: &GetComparatorOutputArgs<'_>) -> Option<u8> {
    let entity = args.world.get_block_entity(args.position)?;
    blocks::chests::unpack_loot_table(args.world, &entity, None);
    let inventory = entity.get_inventory()?;
    Some(calculate_comparator_output(inventory.as_ref()))
}

pub fn calculate_comparator_output(inventory: &dyn pumpkin_inventory::Inventory) -> u8 {
    let size = inventory.size();
    if size == 0 {
        return 0;
    }
    let mut fill_sum = 0.0;
    let mut non_empty_count = 0;
    for i in 0..size {
        let stack = inventory.get_stack(i);
        if !stack.is_empty() {
            let max_stack = stack.get_max_stack_size() as f32;
            let count = stack.item_count as f32;
            fill_sum += count / max_stack;
            non_empty_count += 1;
        }
    }
    if non_empty_count == 0 {
        return 0;
    }
    let percentage = fill_sum / (size as f32);
    let output = 1.0 + percentage * 14.0;
    output.floor() as u8
}
