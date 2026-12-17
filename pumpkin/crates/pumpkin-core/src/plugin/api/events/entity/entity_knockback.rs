use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::vector3::Vector3;

/// Fired when a living entity is about to be knocked back.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityKnockbackEvent {
    pub entity_id: i32,
    /// What pushed the entity.
    pub hit_by_id: Option<i32>,
    /// Who is behind that.
    pub attacker_id: Option<i32>,
    /// A name of Paper's `EntityKnockbackEvent.Cause`.
    pub cause: &'static str,
    pub strength: f64,
    /// What is added to the velocity.
    pub knockback: Vector3<f64>,
}
