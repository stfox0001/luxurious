use pumpkin_macros::{Event, cancellable};

/// Fired when a dead slime, magma cube or sulfur cube is about to split.
#[cancellable]
#[derive(Event, Clone)]
pub struct SlimeSplitEvent {
    pub entity_id: i32,
    pub count: i32,
}
