use crate::world::World;
use pumpkin_data::{Block, BlockStateId};
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a block fades or melts away (e.g. ice, snow).
#[cancellable]
#[derive(Event, Clone)]
pub struct BlockFadeEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The position of the fading block.
    pub block_pos: BlockPos,

    /// The block fading.
    pub block: &'static Block,

    /// The state it turns into.
    pub new_state_id: BlockStateId,
}

impl BlockFadeEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        block_pos: BlockPos,
        block: &'static Block,
        new_state_id: BlockStateId,
    ) -> Self {
        Self {
            world,
            block_pos,
            block,
            new_state_id,
            cancelled: false,
        }
    }
}
