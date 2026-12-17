use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::world::World;

/// Fired when a vault is about to show another item.
#[cancellable]
#[derive(Event, Clone)]
pub struct VaultDisplayItemEvent {
    pub block_pos: BlockPos,
    pub world: Arc<World>,
    pub item: ItemStack,
}
