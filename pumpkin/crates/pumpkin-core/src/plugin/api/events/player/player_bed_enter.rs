use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::text::TextComponent;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a player is about to lie down, or cannot. Starts cancelled if there is a problem.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerBedEnterEvent {
    pub player: Arc<Player>,
    pub bed_pos: BlockPos,
    /// A name of Bukkit's `BedEnterResult`.
    pub result: &'static str,
    /// What the player is told about the problem.
    pub error_message: Option<TextComponent>,
    /// Whether a plugin forbids the bed, so that the player is not told about the problem.
    pub denied: bool,
    /// A name of Paper's `BedRuleResult`.
    pub can_sleep: &'static str,
    /// A name of Paper's `BedRuleResult`.
    pub can_set_spawn: &'static str,
}

impl PlayerEvent for PlayerBedEnterEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
