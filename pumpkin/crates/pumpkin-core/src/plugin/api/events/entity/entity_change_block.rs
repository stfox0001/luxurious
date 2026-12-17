use std::sync::Arc;

use pumpkin_data::BlockStateId;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;

use crate::{plugin::api::events::block::block_state_name, world::World};

/// An event that occurs when an entity changes a block in the world.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityChangeBlockEvent {
    /// The world the event happens in.
    pub world: Arc<World>,
    /// The ID of the entity. A block that starts to fall is not in the world yet.
    pub entity_id: i32,
    /// Position of the block.
    pub block_pos: BlockPos,
    /// The new block state identifier.
    pub new_block: String,
}

impl EntityChangeBlockEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        entity_id: i32,
        block_pos: BlockPos,
        new_block: String,
    ) -> Self {
        Self {
            world,
            entity_id,
            block_pos,
            new_block,
            cancelled: false,
        }
    }

    /// For an entity that turns the block into exactly `new_state`.
    #[must_use]
    pub fn to_state(
        world: Arc<World>,
        entity_id: i32,
        block_pos: BlockPos,
        new_state: BlockStateId,
    ) -> Self {
        Self::new(world, entity_id, block_pos, block_state_name(new_state))
    }
}
