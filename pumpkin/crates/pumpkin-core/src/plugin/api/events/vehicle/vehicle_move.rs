use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::vector3::Vector3;

/// Fired after a tick in which a boat or minecart moved.
#[cancellable]
#[derive(Event, Clone)]
pub struct VehicleMoveEvent {
    pub vehicle_id: i32,
    pub from_position: Vector3<f64>,
    pub from_yaw: f32,
    pub from_pitch: f32,
    pub to_position: Vector3<f64>,
    pub to_yaw: f32,
    pub to_pitch: f32,
}
