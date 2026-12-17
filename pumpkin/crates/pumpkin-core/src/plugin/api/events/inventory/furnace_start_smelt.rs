use crate::world::World;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a furnace starts smelting an item.
#[cancellable]
#[derive(Event, Clone)]
pub struct FurnaceStartSmeltEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The position of the furnace block.
    pub block_pos: BlockPos,

    /// The input slot.
    pub source: ItemStack,

    /// The id of the cooking recipe.
    pub recipe_id: String,

    /// Total cooking time required in ticks.
    pub cooking_time: u32,
}

impl FurnaceStartSmeltEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        block_pos: BlockPos,
        source: ItemStack,
        recipe_id: String,
        cooking_time: u32,
    ) -> Self {
        Self {
            world,
            block_pos,
            source,
            recipe_id,
            cooking_time,
            cancelled: false,
        }
    }
}
