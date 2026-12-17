use pumpkin_macros::{Event, cancellable};
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired before a player attacks an entity.
#[cancellable]
#[derive(Event, Clone)]
pub struct PrePlayerAttackEntityEvent {
    pub player: Arc<Player>,
    pub target_id: i32,
    /// False for what takes no attack, such as a painting.
    pub will_attack: bool,
}

impl PlayerEvent for PrePlayerAttackEntityEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
