use crate::world::World;
use pumpkin_data::{Block, BlockStateId};
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a block forms naturally (e.g. ice, snow, cobblestone).
#[cancellable]
#[derive(Event, Clone)]
pub struct BlockFormEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The position where the block forms.
    pub block_pos: BlockPos,

    /// The formed block type.
    pub block: &'static Block,

    /// The state that is placed.
    pub new_state_id: BlockStateId,
}

impl BlockFormEvent {
    #[must_use]
    pub const fn new(world: Arc<World>, block_pos: BlockPos, block: &'static Block) -> Self {
        Self {
            world,
            block_pos,
            block,
            new_state_id: block.default_state.id,
            cancelled: false,
        }
    }

    #[must_use]
    pub const fn of_state(
        world: Arc<World>,
        block_pos: BlockPos,
        new_state_id: BlockStateId,
    ) -> Self {
        Self {
            world,
            block_pos,
            block: new_state_id.to_block(),
            new_state_id,
            cancelled: false,
        }
    }
}
