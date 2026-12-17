use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a piston extends.
#[cancellable]
#[derive(Event, Clone)]
pub struct BlockPistonExtendEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The blocks the piston will move.
    pub blocks: Vec<BlockPos>,

    pub block_pos: BlockPos,
    pub direction: String,
}

impl BlockPistonExtendEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        blocks: Vec<BlockPos>,
        block_pos: BlockPos,
        direction: String,
    ) -> Self {
        Self {
            world,
            blocks,
            block_pos,
            direction,
            cancelled: false,
        }
    }
}

/// An event that occurs when a piston retracts.
#[cancellable]
#[derive(Event, Clone)]
pub struct BlockPistonRetractEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The blocks the piston will move.
    pub blocks: Vec<BlockPos>,

    pub block_pos: BlockPos,
    pub direction: String,
}

impl BlockPistonRetractEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        blocks: Vec<BlockPos>,
        block_pos: BlockPos,
        direction: String,
    ) -> Self {
        Self {
            world,
            blocks,
            block_pos,
            direction,
            cancelled: false,
        }
    }
}
