use pumpkin_data::BlockStateId;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::world::World;

/// Fired when a flowing fluid is about to rise, sink or dry up.
#[cancellable]
#[derive(Event, Clone)]
pub struct FluidLevelChangeEvent {
    pub block_pos: BlockPos,
    pub world: Arc<World>,
    pub new_state_id: BlockStateId,
}
