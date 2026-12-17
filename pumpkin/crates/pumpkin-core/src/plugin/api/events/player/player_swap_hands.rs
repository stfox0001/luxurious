use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a player is about to swap the items in its hands.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerSwapHandItemsEvent {
    pub player: Arc<Player>,
    /// What the main hand gets.
    pub main_hand_item: ItemStack,
    /// What the off hand gets.
    pub off_hand_item: ItemStack,
}

impl PlayerEvent for PlayerSwapHandItemsEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
