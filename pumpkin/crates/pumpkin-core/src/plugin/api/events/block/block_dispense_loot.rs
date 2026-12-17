use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::entity::player::Player;
use crate::world::World;

/// Fired when a vault or a trial spawner is about to give out its loot.
#[cancellable]
#[derive(Event, Clone)]
pub struct BlockDispenseLootEvent {
    pub block_pos: BlockPos,
    pub world: Arc<World>,
    pub items: Vec<ItemStack>,
    /// Who unlocked the vault.
    pub player: Option<Arc<Player>>,
    pub loot_table: String,
}
