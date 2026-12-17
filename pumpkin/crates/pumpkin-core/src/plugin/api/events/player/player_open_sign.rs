use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when the editor of a sign is about to open.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerOpenSignEvent {
    pub player: Arc<Player>,
    pub block_pos: BlockPos,
    pub is_front: bool,
    /// A name of Paper's `PlayerOpenSignEvent.Cause`.
    pub cause: &'static str,
}

impl PlayerEvent for PlayerOpenSignEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
