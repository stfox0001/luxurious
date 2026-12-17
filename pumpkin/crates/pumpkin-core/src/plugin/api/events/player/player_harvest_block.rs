use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a player is about to pick sweet berries or glow berries.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerHarvestBlockEvent {
    pub player: Arc<Player>,
    pub block_pos: BlockPos,
    pub harvested_items: Vec<ItemStack>,
}

impl PlayerEvent for PlayerHarvestBlockEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
