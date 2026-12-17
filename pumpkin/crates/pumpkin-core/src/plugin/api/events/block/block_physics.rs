use crate::world::World;
use pumpkin_data::BlockStateId;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a block physics check is run.
#[cancellable]
#[derive(Event, Clone)]
pub struct BlockPhysicsEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    pub block_pos: BlockPos,
    /// The state of the block at `block_pos`.
    pub state: BlockStateId,
    pub changed_pos: BlockPos,
}

impl BlockPhysicsEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        block_pos: BlockPos,
        state: BlockStateId,
        changed_pos: BlockPos,
    ) -> Self {
        Self {
            world,
            block_pos,
            state,
            changed_pos,
            cancelled: false,
        }
    }
}
