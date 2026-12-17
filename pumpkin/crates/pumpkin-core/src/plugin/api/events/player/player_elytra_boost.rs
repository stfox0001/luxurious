use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::Hand;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a gliding player is about to boost with a firework rocket.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerElytraBoostEvent {
    pub player: Arc<Player>,
    /// The rocket, which is not in the world yet. `get-entity-by-id` finds it during the event.
    pub firework_id: i32,
    pub item: ItemStack,
    pub hand: Hand,
    pub should_consume: bool,
}

impl PlayerEvent for PlayerElytraBoostEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
