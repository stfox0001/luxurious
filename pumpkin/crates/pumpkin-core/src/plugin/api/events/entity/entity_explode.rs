use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use std::sync::Arc;

/// An event that occurs when an entity explodes.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityExplodeEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The blocks the explosion will destroy. Plugins may remove entries.
    pub blocks: Vec<BlockPos>,

    /// The ID of the exploding entity.
    pub entity_id: i32,

    /// The position where the explosion occurred.
    pub position: Vector3<f64>,

    /// The yield rate of blocks destroyed.
    pub yield_rate: f32,

    /// Whether the explosion only triggers blocks such as doors and levers.
    pub triggers_blocks: bool,

    /// Whether the explosion destroys a part of the drops.
    pub drop_decay: bool,
}

impl EntityExplodeEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        blocks: Vec<BlockPos>,
        entity_id: i32,
        position: Vector3<f64>,
        yield_rate: f32,
        triggers_blocks: bool,
        drop_decay: bool,
    ) -> Self {
        Self {
            world,
            blocks,
            entity_id,
            position,
            yield_rate,
            triggers_blocks,
            drop_decay,
            cancelled: false,
        }
    }
}
