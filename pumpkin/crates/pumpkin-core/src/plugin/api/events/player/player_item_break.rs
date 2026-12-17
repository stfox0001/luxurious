use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::Event;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when an item of a player has lost all its durability.
#[derive(Event, Clone)]
pub struct PlayerItemBreakEvent {
    pub player: Arc<Player>,
    /// The item before it vanishes.
    pub item: ItemStack,
}

impl PlayerEvent for PlayerItemBreakEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
