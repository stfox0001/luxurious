use crate::world::World;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a campfire starts cooking an item.
#[cancellable]
#[derive(Event, Clone)]
pub struct CampfireStartEvent {
    /// The position of the campfire.
    pub block_pos: BlockPos,

    /// The world the event happens in.
    pub world: Arc<World>,

    /// The item on the campfire.
    pub item: ItemStack,

    /// The slot the item lies in.
    pub slot: u8,

    /// The id of the cooking recipe.
    pub recipe_id: String,

    /// Total cooking time required in ticks.
    pub cooking_time: i32,
}

impl CampfireStartEvent {
    #[must_use]
    pub const fn new(
        block_pos: BlockPos,
        world: Arc<World>,
        item: ItemStack,
        slot: u8,
        recipe_id: String,
        cooking_time: i32,
    ) -> Self {
        Self {
            block_pos,
            world,
            item,
            slot,
            recipe_id,
            cooking_time,
            cancelled: false,
        }
    }
}
