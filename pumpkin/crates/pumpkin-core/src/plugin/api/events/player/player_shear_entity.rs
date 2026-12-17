use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::Hand;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a player is about to shear an entity.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerShearEntityEvent {
    pub player: Arc<Player>,
    pub entity_id: i32,
    /// The shears.
    pub item: ItemStack,
    pub hand: Hand,
    /// What the entity is about to drop.
    pub drops: Vec<ItemStack>,
}

impl PlayerEvent for PlayerShearEntityEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
