use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::vector3::Vector3;
use std::sync::Arc;

use crate::world::World;

/// Fired before an entity is added to the world.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntitySpawnEvent {
    pub entity_id: i32,
    /// The numeric id of the entity type.
    pub entity_type: String,
    pub position: Vector3<f64>,
    pub world: Arc<World>,
    /// See `CreatureSpawnReason`, only meant for mobs.
    pub spawn_reason: &'static str,
}
