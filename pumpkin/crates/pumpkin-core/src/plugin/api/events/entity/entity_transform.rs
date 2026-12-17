use pumpkin_macros::{Event, cancellable};

/// Fired when a mob is about to be replaced by others.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityTransformEvent {
    pub entity_id: i32,
    pub new_entity_ids: Vec<i32>,
    pub transform_reason: &'static str,
}
