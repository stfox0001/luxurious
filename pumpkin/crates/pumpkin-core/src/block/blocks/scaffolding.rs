use pumpkin_data::block_properties::ScaffoldingLikeProperties;
use pumpkin_data::fluid::Fluid;
use pumpkin_data::{Block, BlockDirection, BlockStateId};
use pumpkin_macros::pumpkin_block;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::{BlockAccessor, BlockFlags};

use crate::block::{
    BlockBehaviour, CanPlaceAtArgs, GetStateForNeighborUpdateArgs, OnPlaceArgs,
    OnScheduledTickArgs, PlacedArgs,
};
use crate::entity::falling::FallingEntity;

/// Vanilla `ScaffoldingBlock.SHAPE_UNSTABLE_BOTTOM`.
const UNSTABLE_BOTTOM: BoundingBox = BoundingBox::new(
    pumpkin_util::math::vector3::Vector3::new(0.0, 0.0, 0.0),
    pumpkin_util::math::vector3::Vector3::new(1.0, 0.125, 1.0),
);

/// Vanilla `ScaffoldingBlock.getCollisionShape` for an entity whose feet are at `bottom`
/// (`EntityCollisionContext.entityBottom`), sneaking or not (`isDescending`). Block-local boxes;
/// the stable shape is the one of the block data.
pub(crate) fn collision_shapes_for(
    state_id: BlockStateId,
    position: &BlockPos,
    bottom: f64,
    descending: bool,
) -> Vec<BoundingBox> {
    // `isAbove(shape, pos, true)`: `entityBottom > pos.y + shape.maxY - 1.0E-5F`.
    let above = |max_y: f64| bottom > f64::from(position.0.y) + max_y - f64::from(1.0e-5f32);
    if above(1.0) && !descending {
        return pumpkin_data::BlockState::from_id(state_id)
            .get_block_collision_shapes()
            .collect();
    }
    let props = ScaffoldingLikeProperties::from_state_id(state_id);
    // `SHAPE_BELOW_BLOCK` is the block one down: its top is at 0.
    if props.distance != 0 && props.bottom && above(0.0) {
        vec![UNSTABLE_BOTTOM]
    } else {
        Vec::new()
    }
}

#[pumpkin_block("minecraft:scaffolding")]
pub struct ScaffoldingBlock;

impl ScaffoldingBlock {
    #[must_use]
    pub fn get_distance(world: &dyn BlockAccessor, pos: &BlockPos) -> u8 {
        let below_pos = pos.down();
        let (below_block, below_state) = world.get_block_and_state(&below_pos);
        // Vanilla `ScaffoldingBlock.getDistance`: the scaffolding below is only the starting
        // value, a closer one beside still wins.
        let mut min_dist = 7u8;
        if below_block == &Block::SCAFFOLDING {
            min_dist = ScaffoldingLikeProperties::from_state_id(below_state.id).distance;
        } else if below_state.is_side_solid(BlockDirection::Up) {
            return 0;
        }

        for dir in BlockDirection::horizontal() {
            let neighbor_pos = pos.offset(dir.to_offset());
            let (neighbor_block, neighbor_state) = world.get_block_and_state(&neighbor_pos);
            if neighbor_block == &Block::SCAFFOLDING {
                let dist = ScaffoldingLikeProperties::from_state_id(neighbor_state.id).distance;
                min_dist = min_dist.min(dist.saturating_add(1));
                if min_dist == 1 {
                    break;
                }
            }
        }
        min_dist.min(7)
    }

    #[must_use]
    pub fn is_bottom(world: &dyn BlockAccessor, pos: &BlockPos, distance: u8) -> bool {
        distance > 0 && world.get_block(&pos.down()) != &Block::SCAFFOLDING
    }
}

impl BlockBehaviour for ScaffoldingBlock {
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        Self::get_distance(args.block_accessor, args.position) < 7
    }

    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let distance = Self::get_distance(args.world, args.position);
        let mut props = ScaffoldingLikeProperties::default(args.block);
        props.distance = distance;
        props.bottom = Self::is_bottom(args.world, args.position, distance);
        props.waterlogged = args.replacing.water_source();
        props.to_state_id(args.block)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        args.world
            .schedule_block_tick(args.block, *args.position, 1, TickPriority::Normal);
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let props = ScaffoldingLikeProperties::from_state_id(args.state_id);
        if props.waterlogged {
            args.world.schedule_fluid_tick(
                &Fluid::WATER,
                *args.position,
                pumpkin_data::fluid::Fluid::WATER.flow.tick_delay,
                TickPriority::Normal,
            );
        }
        args.world
            .schedule_block_tick(args.block, *args.position, 1, TickPriority::Normal);
        args.state_id
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state = args.world.get_block_state(args.position);
        let props = ScaffoldingLikeProperties::from_state_id(state.id);
        let distance = Self::get_distance(args.world.as_ref(), args.position);
        let mut new_props = props;
        new_props.distance = distance;
        new_props.bottom = Self::is_bottom(args.world.as_ref(), args.position, distance);
        let new_state_id = new_props.to_state_id(args.block);

        let falls = new_props.distance == 7
            && args.world.may_fade(
                args.position,
                if props.waterlogged {
                    Block::WATER.default_state.id
                } else {
                    BlockStateId::AIR
                },
            );
        if falls {
            if props.distance == 7 {
                FallingEntity::replace_spawn(args.world, *args.position, new_state_id);
            } else {
                args.world
                    .break_block(args.position, None, BlockFlags::NOTIFY_ALL);
            }
        } else if state.id != new_state_id {
            args.world
                .set_block_state(args.position, new_state_id, BlockFlags::NOTIFY_ALL);
        }
    }
}
