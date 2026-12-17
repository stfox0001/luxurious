use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// What a hopper searches a container for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HopperContainerType {
    Source,
    Destination,
}

/// An event that occurs when a hopper searches for a container inventory. A cancelled search finds
/// nothing.
#[cancellable]
#[derive(Event, Clone)]
pub struct HopperInventorySearchEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The block position of the hopper.
    pub block_pos: BlockPos,

    /// The target search position.
    pub search_pos: BlockPos,

    /// What the hopper wants to do with the container.
    pub container_type: HopperContainerType,

    /// Whether there is a container.
    pub has_container: bool,

    /// The container minecart or chest boat, `None` for a block.
    pub container_entity_id: Option<i32>,
}

impl HopperInventorySearchEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        block_pos: BlockPos,
        search_pos: BlockPos,
        container_type: HopperContainerType,
        has_container: bool,
        container_entity_id: Option<i32>,
    ) -> Self {
        Self {
            world,
            block_pos,
            search_pos,
            container_type,
            has_container,
            container_entity_id,
            cancelled: false,
        }
    }
}
