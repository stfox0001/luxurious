use crate::entity::player::Player;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::Hand;
use std::sync::Arc;

/// An event that occurs when a player has finished consuming an item (food, potion, etc.), before
/// it takes effect.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerItemConsumeEvent {
    /// The player consuming the item.
    pub player: Arc<Player>,

    /// The registry name of the item being consumed.
    pub item_name: String,

    /// The hand holding the item.
    pub hand: Hand,

    /// An item that is consumed instead. What is left of it replaces the whole stack in the hand.
    pub other_item: Option<ItemStack>,

    /// What the hand holds afterwards, instead of what is left of the consumed item.
    pub replacement: Option<ItemStack>,
}

impl PlayerItemConsumeEvent {
    #[must_use]
    pub const fn new(player: Arc<Player>, item_name: String, hand: Hand) -> Self {
        Self {
            player,
            item_name,
            hand,
            other_item: None,
            replacement: None,
            cancelled: false,
        }
    }
}
