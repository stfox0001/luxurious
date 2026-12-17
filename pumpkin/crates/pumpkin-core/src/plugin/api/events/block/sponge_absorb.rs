use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a sponge absorbs water.
#[cancellable]
#[derive(Event, Clone)]
pub struct SpongeAbsorbEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    pub block_pos: BlockPos,

    /// The blocks that lose their water. Blocks taken out of the list stay wet.
    pub blocks: Vec<BlockPos>,
}

impl SpongeAbsorbEvent {
    #[must_use]
    pub const fn new(world: Arc<World>, block_pos: BlockPos, blocks: Vec<BlockPos>) -> Self {
        Self {
            world,
            block_pos,
            blocks,
            cancelled: false,
        }
    }
}
