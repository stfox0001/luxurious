use pumpkin_data::damage::DamageType;
use pumpkin_macros::{Event, cancellable};

/// Fired when damage is about to destroy a boat or minecart.
#[cancellable]
#[derive(Event, Clone)]
pub struct VehicleDestroyEvent {
    pub vehicle_id: i32,
    pub damage_type: DamageType,
    pub direct_id: Option<i32>,
    pub attacker_id: Option<i32>,
}
