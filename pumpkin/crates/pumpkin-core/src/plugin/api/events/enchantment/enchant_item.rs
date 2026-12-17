use pumpkin_data::Enchantment;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::entity::player::Player;

/// Fired when a player is about to enchant an item at a table.
#[cancellable]
#[derive(Event, Clone)]
pub struct EnchantItemEvent {
    pub player: Arc<Player>,
    pub block_pos: BlockPos,
    pub item: ItemStack,
    pub exp_level_cost: i32,
    pub enchantments_to_add: Vec<(&'static Enchantment, i32)>,
    /// The enchantment the table showed.
    pub hint: &'static str,
    pub hint_level: i32,
    pub option: i32,
}
