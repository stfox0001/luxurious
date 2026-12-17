use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::world::World;

/// Fired when a dispenser is about to shear an entity.
#[cancellable]
#[derive(Event, Clone)]
pub struct BlockShearEntityEvent {
    pub block_pos: BlockPos,
    pub world: Arc<World>,
    pub entity_id: i32,
    /// The shears.
    pub item: ItemStack,
    /// What the entity is about to drop.
    pub drops: Vec<ItemStack>,
}
