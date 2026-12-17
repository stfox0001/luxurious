use pumpkin_data::BlockDirection;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::entity::player::Player;

/// An event that occurs when a player starts to mine a block.
#[cancellable]
#[derive(Event, Clone)]
pub struct BlockDamageEvent {
    pub player: Arc<Player>,
    pub block_pos: BlockPos,
    pub face: BlockDirection,
    pub item: ItemStack,
    pub insta_break: bool,
}
