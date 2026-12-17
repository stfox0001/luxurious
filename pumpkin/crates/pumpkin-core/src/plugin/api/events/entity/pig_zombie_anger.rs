use pumpkin_macros::{Event, cancellable};

/// An event that occurs when a pig zombie becomes angry.
#[cancellable]
#[derive(Event, Clone)]
pub struct PigZombieAngerEvent {
    pub entity_id: i32,
    pub target_id: Option<i32>,
    pub new_anger: i32,
}
