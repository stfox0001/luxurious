use pumpkin_data::damage::DamageType;
use pumpkin_macros::{Event, cancellable};

/// Fired when a boat or minecart is about to take damage.
#[cancellable]
#[derive(Event, Clone)]
pub struct VehicleDamageEvent {
    pub vehicle_id: i32,
    pub damage_type: DamageType,
    /// What touched the vehicle, such as an arrow.
    pub direct_id: Option<i32>,
    /// Who is behind it, such as the shooter.
    pub attacker_id: Option<i32>,
    pub damage: f32,
}
