use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};

/// Fired when a piglin is about to throw what it gives for an ingot.
#[cancellable]
#[derive(Event, Clone)]
pub struct PiglinBarterEvent {
    pub entity_id: i32,
    pub input_item: ItemStack,
    pub outcome: Vec<ItemStack>,
}
