use std::sync::Arc;

use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::vector3::Vector3;

use crate::world::World;

/// An event that occurs when an entity (not a player) leaves a portal.
///
/// Paper `Entity.teleport(TeleportTransition)` with a portal process, after `EntityTeleportEvent`:
/// `EntityPortalExitEvent(entity, entity.getLocation(), to, before, after)`. A listener can
/// change the destination and the velocity after it (`setTo`, `setAfter`); cancelling sends the
/// entity to the `from` coordinates in the destination world with the velocity before.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityPortalExitEvent {
    /// Entity ID.
    pub entity_id: i32,
    /// The world the entity is in.
    pub from_world: Arc<World>,
    /// Where the entity is.
    pub from_position: Vector3<f64>,
    pub from_yaw: f32,
    pub from_pitch: f32,
    /// The destination world.
    pub to_world: Arc<World>,
    /// The destination.
    pub to_position: Vector3<f64>,
    pub to_yaw: f32,
    pub to_pitch: f32,
    /// The velocity before the portal.
    pub before: Vector3<f64>,
    /// The velocity after the portal.
    pub after: Vector3<f64>,
}
