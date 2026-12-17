use pumpkin_macros::{Event, cancellable};

/// An event that occurs when an animal enters love mode for breeding.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityEnterLoveModeEvent {
    pub entity_id: i32,
    pub human_entity_id: Option<i32>,
    pub ticks_in_love: i32,
}
