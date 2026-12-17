use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::Event;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired on the tick after a slot of the inventory of a player changed.
#[derive(Event, Clone)]
pub struct PlayerInventorySlotChangeEvent {
    pub player: Arc<Player>,
    /// The slot in the open menu.
    pub raw_slot: i32,
    pub old_item: ItemStack,
    pub new_item: ItemStack,
}

impl PlayerEvent for PlayerInventorySlotChangeEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
