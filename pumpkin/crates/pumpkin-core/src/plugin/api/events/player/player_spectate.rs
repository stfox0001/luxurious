use pumpkin_macros::{Event, cancellable};
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a spectator looks through other eyes.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerSpectateEvent {
    pub player: Arc<Player>,
    /// The player itself if it looked through its own eyes.
    pub old_id: i32,
    /// The player itself to stop.
    pub new_id: i32,
}

impl PlayerEvent for PlayerSpectateEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
