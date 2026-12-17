use pumpkin_data::BlockDirection;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;

/// Fired when a bottle o' enchanting is about to break.
#[cancellable]
#[derive(Event, Clone)]
pub struct ExpBottleEvent {
    pub entity_id: i32,
    pub hit_entity_id: Option<i32>,
    /// The block it hit.
    pub block_pos: Option<BlockPos>,
    pub face: Option<BlockDirection>,
    pub experience: i32,
    pub show_effect: bool,
}
