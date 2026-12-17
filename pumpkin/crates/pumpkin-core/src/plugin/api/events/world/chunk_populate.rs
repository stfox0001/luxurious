use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::vector2::Vector2;
use std::sync::Arc;

/// An event that occurs when a chunk is populated / generated.
///
/// Fired once per new chunk, after its `ChunkLoad` (with `is_new_chunk`) and
/// entities-load events, as Paper's `LevelChunk.loadCallback` does. Like Paper's
/// event it cannot be cancelled; the flag is kept for the plugin interfaces and
/// ignored.
#[cancellable]
#[derive(Event, Clone)]
pub struct ChunkPopulateEvent {
    /// The world the chunk belongs to.
    pub world: Arc<World>,
    /// Chunk coordinates.
    pub chunk_pos: Vector2<i32>,
}

impl ChunkPopulateEvent {
    #[must_use]
    pub const fn new(world: Arc<World>, chunk_pos: Vector2<i32>) -> Self {
        Self {
            world,
            chunk_pos,
            cancelled: false,
        }
    }
}
