use pumpkin_macros::{Event, cancellable};
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a player is about to pick up an experience orb.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerPickupExperienceEvent {
    pub player: Arc<Player>,
    pub orb_id: i32,
}

impl PlayerEvent for PlayerPickupExperienceEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
