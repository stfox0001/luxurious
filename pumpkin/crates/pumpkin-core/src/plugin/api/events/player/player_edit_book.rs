use pumpkin_macros::{Event, cancellable};
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a player is about to save or sign a book.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerEditBookEvent {
    pub player: Arc<Player>,
    /// The hotbar slot, 40 for the off hand.
    pub slot: u32,
    pub pages: Vec<String>,
    pub title: Option<String>,
    pub signing: bool,
}

impl PlayerEvent for PlayerEditBookEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
