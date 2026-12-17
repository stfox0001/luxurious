use pumpkin_macros::Event;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a player is about to get the experience of an orb.
#[derive(Event, Clone)]
pub struct PlayerExpChangeEvent {
    pub player: Arc<Player>,
    pub orb_id: Option<i32>,
    pub amount: i32,
}

impl PlayerEvent for PlayerExpChangeEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
