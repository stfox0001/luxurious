use pumpkin_macros::{Event, cancellable};
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired off the tick when a client asks for completions.
#[cancellable]
#[derive(Event, Clone)]
pub struct AsyncTabCompleteEvent {
    pub player: Arc<Player>,
    pub buffer: String,
    pub completions: Vec<String>,
    /// A text component as JSON for each completion, empty for none.
    pub tooltips: Vec<String>,
    /// Send `completions` instead of those of the command.
    pub handled: bool,
}

impl PlayerEvent for AsyncTabCompleteEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
