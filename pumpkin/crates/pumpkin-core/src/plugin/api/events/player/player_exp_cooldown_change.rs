use pumpkin_macros::Event;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when the time until a player can pick up the next experience orb changes.
#[derive(Event, Clone)]
pub struct PlayerExpCooldownChangeEvent {
    pub player: Arc<Player>,
    pub new_cooldown: i32,
    /// `PICKUP_ORB` or `PLUGIN`.
    pub reason: &'static str,
}

impl PlayerEvent for PlayerExpCooldownChangeEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
