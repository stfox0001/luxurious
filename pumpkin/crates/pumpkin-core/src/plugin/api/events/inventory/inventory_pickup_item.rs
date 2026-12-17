use crate::world::World;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a container (like a hopper) picks up an item entity.
#[cancellable]
#[derive(Event, Clone)]
pub struct InventoryPickupItemEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The block position of the container.
    pub block_pos: BlockPos,

    /// The hopper minecart that picks up the item, `None` for a block.
    pub container_entity_id: Option<i32>,

    /// The entity ID of the picked up item.
    pub item_entity_id: i32,

    /// The picked up item.
    pub item: ItemStack,
}

impl InventoryPickupItemEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        block_pos: BlockPos,
        container_entity_id: Option<i32>,
        item_entity_id: i32,
        item: ItemStack,
    ) -> Self {
        Self {
            world,
            block_pos,
            container_entity_id,
            item_entity_id,
            item,
            cancelled: false,
        }
    }
}
