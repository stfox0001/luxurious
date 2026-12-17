use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::vector2::Vector2;
use std::sync::Arc;

/// Fired when a chunk and its entities were loaded.
#[cancellable]
#[derive(Event, Clone)]
pub struct ChunkLoad {
    pub world: Arc<World>,
    pub chunk_pos: Vector2<i32>,
    /// Paper `ChunkLoadEvent.isNewChunk`: true when the chunk became full during
    /// this load (newly generated or finished from a partial save).
    pub is_new_chunk: bool,
}
