use crate::world::World;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a furnace smelts an item.
#[cancellable]
#[derive(Event, Clone)]
pub struct FurnaceSmeltEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The position of the furnace block.
    pub block_pos: BlockPos,

    /// The input slot before one item is used up.
    pub source: ItemStack,

    /// The item that goes into the output slot.
    pub result: ItemStack,

    /// The id of the cooking recipe.
    pub recipe_id: String,
}

impl FurnaceSmeltEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        block_pos: BlockPos,
        source: ItemStack,
        result: ItemStack,
        recipe_id: String,
    ) -> Self {
        Self {
            world,
            block_pos,
            source,
            result,
            recipe_id,
            cancelled: false,
        }
    }
}
