use pumpkin_macros::{Event, cancellable};
use std::sync::Arc;

use crate::entity::player::Player;

/// Fired when an enderman checks whether a player stares at it.
/// Starts cancelled if the player does not.
#[cancellable]
#[derive(Event, Clone)]
pub struct EndermanAttackPlayerEvent {
    pub entity_id: i32,
    pub player: Arc<Player>,
    pub staring: bool,
}
