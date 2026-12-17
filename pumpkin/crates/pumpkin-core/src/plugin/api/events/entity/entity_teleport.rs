use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

/// An event that occurs when an entity teleports.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityTeleportEvent {
    /// The entity ID.
    pub entity_id: i32,

    /// The origin position.
    pub from_position: Vector3<f64>,

    /// The destination position.
    pub to_position: Vector3<f64>,

    /// The end gateway the entity travels through, in its world: Paper then fires
    /// `EntityTeleportEndGatewayEvent` (Entity.java:4055-4060) instead of `EntityTeleportEvent`.
    pub end_gateway: Option<BlockPos>,

    /// The yaw and pitch of the destination. `None`: the entity's own rotation (what listeners
    /// see in `getTo()`); after the listeners it holds the rotation they left in `getTo()`.
    pub to_rotation: Option<(f32, f32)>,
}

impl EntityTeleportEvent {
    #[must_use]
    pub const fn new(
        entity_id: i32,
        from_position: Vector3<f64>,
        to_position: Vector3<f64>,
    ) -> Self {
        Self {
            entity_id,
            from_position,
            to_position,
            end_gateway: None,
            to_rotation: None,
            cancelled: false,
        }
    }
}
