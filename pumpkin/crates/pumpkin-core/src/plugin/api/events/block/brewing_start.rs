use crate::world::World;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a brewing stand starts brewing.
#[cancellable]
#[derive(Event, Clone)]
pub struct BrewingStartEvent {
    /// The position of the brewing stand.
    pub block_pos: BlockPos,

    /// The world the event happens in.
    pub world: Arc<World>,

    /// The ingredient slot.
    pub source: ItemStack,

    /// The ticks until this brew is done.
    pub brewing_time: i32,

    /// The ticks a whole brew takes, the length of the progress bar.
    pub recipe_brew_time: i32,
}

impl BrewingStartEvent {
    #[must_use]
    pub const fn new(
        block_pos: BlockPos,
        world: Arc<World>,
        source: ItemStack,
        brewing_time: i32,
        recipe_brew_time: i32,
    ) -> Self {
        Self {
            block_pos,
            world,
            source,
            brewing_time,
            recipe_brew_time,
            cancelled: false,
        }
    }
}
