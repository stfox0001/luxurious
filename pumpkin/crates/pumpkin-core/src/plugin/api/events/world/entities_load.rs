use pumpkin_macros::Event;
use std::sync::Arc;

use crate::world::World;

/// Fired when the entities of a chunk were loaded.
#[derive(Event, Clone)]
pub struct EntitiesLoadEvent {
    pub world: Arc<World>,
    pub chunk_x: i32,
    pub chunk_z: i32,
    pub entity_ids: Vec<i32>,
}
