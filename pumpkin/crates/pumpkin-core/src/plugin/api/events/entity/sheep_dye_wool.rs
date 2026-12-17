use pumpkin_macros::{Event, cancellable};

/// Fired when a player is about to dye a sheep.
#[cancellable]
#[derive(Event, Clone)]
pub struct SheepDyeWoolEvent {
    pub entity_id: i32,
    pub dye_color: u8,
    pub player_id: Option<i32>,
}
