use crate::world::World;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a hopper, hopper minecart, dropper or crafter moves an item between
/// inventories.
#[cancellable]
#[derive(Event, Clone)]
pub struct InventoryMoveItemEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The source inventory position.
    pub source_pos: BlockPos,

    /// The minecart or chest boat that is the source, `None` for a block.
    pub source_entity_id: Option<i32>,

    /// The destination inventory position.
    pub target_pos: BlockPos,

    /// The minecart or chest boat that is the destination, `None` for a block.
    pub target_entity_id: Option<i32>,

    /// Whether the source pushes the item, otherwise the destination pulls it.
    pub source_initiated: bool,

    /// The moved item. A replaced item arrives instead of the one taken from the source.
    pub item: ItemStack,

    /// Whether a plugin looked at the item. If none did, the answer counts for the other slots of the
    /// same move as well.
    pub item_used: bool,
}

impl InventoryMoveItemEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        source_pos: BlockPos,
        source_entity_id: Option<i32>,
        target_pos: BlockPos,
        target_entity_id: Option<i32>,
        source_initiated: bool,
        item: ItemStack,
    ) -> Self {
        Self {
            world,
            source_pos,
            source_entity_id,
            target_pos,
            target_entity_id,
            source_initiated,
            item,
            item_used: true,
            cancelled: false,
        }
    }
}
