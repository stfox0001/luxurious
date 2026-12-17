use pumpkin_macros::{Event, cancellable};
use pumpkin_util::Hand;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a player takes a leash off an entity.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerUnleashEntityEvent {
    pub player: Arc<Player>,
    pub entity_id: i32,
    pub hand: Hand,
    /// Whether the lead drops.
    pub drop_leash: bool,
}

impl PlayerEvent for PlayerUnleashEntityEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
