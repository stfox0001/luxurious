use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::entity::player::Player;

/// Fired when an enchanting table is about to show its offers.
/// It starts cancelled for items that cannot be enchanted.
#[cancellable]
#[derive(Event, Clone)]
pub struct PrepareItemEnchantEvent {
    pub player: Arc<Player>,
    pub block_pos: BlockPos,
    pub item: ItemStack,
    pub costs: Vec<i32>,
    /// The shown enchantment of each offer, empty where there is none.
    pub enchantments: Vec<String>,
    pub levels: Vec<i32>,
    pub bookshelf_count: i32,
}
