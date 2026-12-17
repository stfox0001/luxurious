use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::world::World;

/// Fired when a bell is about to reveal raiders.
#[cancellable]
#[derive(Event, Clone)]
pub struct BellResonateEvent {
    pub block_pos: BlockPos,
    pub world: Arc<World>,
    /// Those that will glow.
    pub entity_ids: Vec<i32>,
}
