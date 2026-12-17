use pumpkin_data::BlockDirection;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::world::World;

/// Fired when a bell is about to ring.
#[cancellable]
#[derive(Event, Clone)]
pub struct BellRingEvent {
    pub block_pos: BlockPos,
    pub world: Arc<World>,
    pub direction: BlockDirection,
    /// Who rings it.
    pub entity_id: Option<i32>,
}
