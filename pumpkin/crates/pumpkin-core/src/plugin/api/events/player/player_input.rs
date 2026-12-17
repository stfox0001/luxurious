use pumpkin_macros::Event;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when the movement keys that a player holds change.
#[derive(Event, Clone)]
pub struct PlayerInputEvent {
    pub player: Arc<Player>,
    /// The bits of the input packet: forward, backward, left, right, jump, sneak and sprint.
    pub input: u32,
}

impl PlayerEvent for PlayerInputEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
