use pumpkin_macros::Event;

/// Fired when an entity is about to take another pose.
#[derive(Event, Clone)]
pub struct EntityPoseChangeEvent {
    pub entity_id: i32,
    /// The number of the new pose.
    pub pose: u32,
}
