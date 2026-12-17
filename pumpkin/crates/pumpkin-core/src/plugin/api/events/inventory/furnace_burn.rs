use crate::world::World;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when an item is consumed as fuel in a furnace.
#[cancellable]
#[derive(Event, Clone)]
pub struct FurnaceBurnEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The position of the furnace block.
    pub block_pos: BlockPos,

    /// The fuel slot before one item is used up.
    pub fuel: ItemStack,

    /// The burn time in ticks.
    pub burn_time: u32,

    /// Whether the furnace lights up now.
    pub burning: bool,

    /// Whether one fuel item is used up.
    pub consume_fuel: bool,
}

impl FurnaceBurnEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        block_pos: BlockPos,
        fuel: ItemStack,
        burn_time: u32,
    ) -> Self {
        Self {
            world,
            block_pos,
            fuel,
            burn_time,
            burning: true,
            consume_fuel: true,
            cancelled: false,
        }
    }
}
