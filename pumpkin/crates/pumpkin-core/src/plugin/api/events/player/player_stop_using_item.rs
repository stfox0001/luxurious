use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::Event;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a player lets go of an item in use.
#[derive(Event, Clone)]
pub struct PlayerStopUsingItemEvent {
    pub player: Arc<Player>,
    pub item: ItemStack,
    pub ticks: i32,
}

impl PlayerEvent for PlayerStopUsingItemEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
