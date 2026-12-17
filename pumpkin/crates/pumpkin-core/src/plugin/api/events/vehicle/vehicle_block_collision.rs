use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

/// Fired when a vehicle ran into a block.
#[cancellable]
#[derive(Event, Clone)]
pub struct VehicleBlockCollisionEvent {
    pub vehicle_id: i32,
    pub block_pos: BlockPos,
    /// How it was about to move.
    pub velocity: Vector3<f64>,
}
