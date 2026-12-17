use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::text::TextComponent;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a player could not lie down.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerBedFailEnterEvent {
    pub player: Arc<Player>,
    pub bed_pos: BlockPos,
    /// A name of Paper's `FailReason`.
    pub reason: &'static str,
    pub will_explode: bool,
    /// What the player is told.
    pub message: Option<TextComponent>,
    /// A name of Paper's `BedRuleResult`.
    pub can_sleep: &'static str,
    /// A name of Paper's `BedRuleResult`.
    pub can_set_spawn: &'static str,
}

impl PlayerEvent for PlayerBedFailEnterEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
