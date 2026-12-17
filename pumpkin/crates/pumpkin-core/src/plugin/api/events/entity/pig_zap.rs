use pumpkin_macros::{Event, cancellable};

/// Fired when lightning is about to turn a pig or villager into another mob.
#[cancellable]
#[derive(Event, Clone)]
pub struct PigZapEvent {
    pub entity_id: i32,
    pub lightning_id: i32,
    /// The mob that would replace it.
    pub pig_zombie_id: i32,
}
