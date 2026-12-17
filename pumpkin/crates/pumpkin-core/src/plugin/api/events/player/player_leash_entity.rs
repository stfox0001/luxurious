use pumpkin_macros::{Event, cancellable};
use pumpkin_util::Hand;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a player ties an entity to themselves, a fence or another entity.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerLeashEntityEvent {
    pub player: Arc<Player>,
    pub entity_id: i32,
    pub holder_id: i32,
    pub hand: Hand,
}

impl PlayerEvent for PlayerLeashEntityEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
