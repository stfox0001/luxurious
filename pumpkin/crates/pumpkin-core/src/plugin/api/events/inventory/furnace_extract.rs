use crate::entity::player::Player;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::Event;
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a player extracts items from a furnace output slot.
#[derive(Event, Clone)]
pub struct FurnaceExtractEvent {
    /// The player taking the item.
    pub player: Arc<Player>,

    /// The position of the furnace block.
    pub block_pos: BlockPos,

    /// The extracted item.
    pub item: ItemStack,

    /// The amount of item extracted.
    pub item_amount: u32,

    /// The experience one of the recipes gives for extracting, rounded down when it is dropped.
    pub exp_gained: f32,
}

impl FurnaceExtractEvent {
    #[must_use]
    pub const fn new(
        player: Arc<Player>,
        block_pos: BlockPos,
        item: ItemStack,
        item_amount: u32,
        exp_gained: f32,
    ) -> Self {
        Self {
            player,
            block_pos,
            item,
            item_amount,
            exp_gained,
        }
    }
}
