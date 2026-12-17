use pumpkin_macros::Event;
use std::sync::Arc;

use crate::world::World;

/// Fired when a chunk is about to be unloaded.
#[derive(Event, Clone)]
pub struct ChunkUnloadEvent {
    pub world: Arc<World>,
    pub chunk_x: i32,
    pub chunk_z: i32,
}
