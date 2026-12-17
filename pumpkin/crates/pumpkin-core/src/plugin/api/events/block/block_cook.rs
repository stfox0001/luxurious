use crate::world::World;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a campfire finishes cooking an item.
#[cancellable]
#[derive(Event, Clone)]
pub struct BlockCookEvent {
    /// The position of the campfire.
    pub block_pos: BlockPos,

    /// The world the event happens in.
    pub world: Arc<World>,

    /// The item on the campfire.
    pub source: ItemStack,

    /// The item it turns into.
    pub result: ItemStack,

    /// The id of the cooking recipe, `None` for an item without one.
    pub recipe_id: Option<String>,
}

impl BlockCookEvent {
    #[must_use]
    pub const fn new(
        block_pos: BlockPos,
        world: Arc<World>,
        source: ItemStack,
        result: ItemStack,
        recipe_id: Option<String>,
    ) -> Self {
        Self {
            block_pos,
            world,
            source,
            result,
            recipe_id,
            cancelled: false,
        }
    }
}
