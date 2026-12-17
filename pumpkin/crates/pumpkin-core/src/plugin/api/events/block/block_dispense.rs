use crate::world::World;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use std::sync::Arc;

/// An event that occurs when a dispenser or dropper releases an item.
#[cancellable]
#[derive(Event, Clone)]
pub struct BlockDispenseEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The position of the dispenser or dropper.
    pub block_pos: BlockPos,

    /// The released item.
    pub item: ItemStack,

    /// The velocity of a dropped item. Depending on the item it is the direction of a projectile, the
    /// position of a spawned entity or the block in front.
    pub velocity: Vector3<f64>,
}

impl BlockDispenseEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        block_pos: BlockPos,
        item: ItemStack,
        velocity: Vector3<f64>,
    ) -> Self {
        Self {
            world,
            block_pos,
            item,
            velocity,
            cancelled: false,
        }
    }
}
