use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::Event;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired on the tick after the armor of a player changed.
#[derive(Event, Clone)]
pub struct PlayerArmorChangeEvent {
    pub player: Arc<Player>,
    /// HEAD, CHEST, LEGS or FEET.
    pub slot: &'static str,
    pub old_item: ItemStack,
    pub new_item: ItemStack,
}

impl PlayerEvent for PlayerArmorChangeEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
