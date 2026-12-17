use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a block explodes.
#[cancellable]
#[derive(Event, Clone)]
pub struct BlockExplodeEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The blocks the explosion will destroy. Plugins may remove entries.
    pub blocks: Vec<BlockPos>,

    pub block_pos: BlockPos,
    pub yield_rate: f32,

    /// Whether the explosion only triggers blocks such as doors and levers.
    pub triggers_blocks: bool,

    /// Whether the explosion destroys a part of the drops.
    pub drop_decay: bool,
}

impl BlockExplodeEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        blocks: Vec<BlockPos>,
        block_pos: BlockPos,
        yield_rate: f32,
        triggers_blocks: bool,
        drop_decay: bool,
    ) -> Self {
        Self {
            world,
            blocks,
            block_pos,
            yield_rate,
            triggers_blocks,
            drop_decay,
            cancelled: false,
        }
    }
}
