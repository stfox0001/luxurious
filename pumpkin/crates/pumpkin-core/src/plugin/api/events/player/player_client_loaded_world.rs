use pumpkin_macros::Event;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when the client of a player has loaded the world.
#[derive(Event, Clone)]
pub struct PlayerClientLoadedWorldEvent {
    pub player: Arc<Player>,
    /// The client did not say so in time.
    pub timeout: bool,
}

impl PlayerEvent for PlayerClientLoadedWorldEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
