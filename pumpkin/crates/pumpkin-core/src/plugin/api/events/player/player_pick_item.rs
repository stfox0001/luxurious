use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a player picks the item of a block or an entity.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerPickItemEvent {
    pub player: Arc<Player>,
    pub block_pos: Option<BlockPos>,
    pub entity_id: Option<i32>,
    pub item: ItemStack,
    pub include_data: bool,
    /// The hotbar slot to select.
    pub target_slot: i32,
    /// Where the player has the item, -1 if nowhere.
    pub source_slot: i32,
}

impl PlayerEvent for PlayerPickItemEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
