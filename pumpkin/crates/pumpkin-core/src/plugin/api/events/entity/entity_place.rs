use pumpkin_data::BlockDirection;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::Hand;
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::entity::player::Player;

/// Fired when a player's item is about to put an entity into the world.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityPlaceEvent {
    pub entity_id: i32,
    pub player: Option<Arc<Player>>,
    /// The block that was clicked.
    pub block_pos: BlockPos,
    pub face: BlockDirection,
    pub hand: Hand,
}
