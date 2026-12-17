use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a player is about to get up.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerBedLeaveEvent {
    pub player: Arc<Player>,
    pub bed_pos: BlockPos,
}

impl PlayerEvent for PlayerBedLeaveEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
