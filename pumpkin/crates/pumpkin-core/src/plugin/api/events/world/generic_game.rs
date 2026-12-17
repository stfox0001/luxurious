use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::vector3::Vector3;
use std::sync::Arc;

/// An event that occurs when a generic game event is triggered in a world.
#[cancellable]
#[derive(Event, Clone)]
pub struct GenericGameEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The key or type of the game event.
    pub event_key: String,

    /// The position where the game event occurred.
    pub position: Vector3<f64>,
}

impl GenericGameEvent {
    #[must_use]
    pub const fn new(world: Arc<World>, event_key: String, position: Vector3<f64>) -> Self {
        Self {
            world,
            event_key,
            position,
            cancelled: false,
        }
    }
}
