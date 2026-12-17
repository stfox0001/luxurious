use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::vector3::Vector3;
use std::sync::Arc;

use crate::entity::player::Player;

use super::PlayerEvent;

/// Paper `PlayerJumpEvent`: a player on the ground sends a move upwards that leaves it.
///
/// Fired after the "moved too quickly" check and before the server repeats the move. If it is
/// cancelled, the player is sent to `from` (which a handler may change) and the move is dropped;
/// `to` is only information.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerJumpEvent {
    /// The player who jumped.
    pub player: Arc<Player>,
    /// Where plugins last saw the player (Paper `lastPos`).
    pub from: Vector3<f64>,
    pub from_yaw: f32,
    pub from_pitch: f32,
    /// The position of the move packet.
    pub to: Vector3<f64>,
    pub to_yaw: f32,
    pub to_pitch: f32,
}

impl PlayerJumpEvent {
    /// Creates a new, not cancelled `PlayerJumpEvent`.
    #[must_use]
    pub const fn new(
        player: Arc<Player>,
        from: (Vector3<f64>, f32, f32),
        to: (Vector3<f64>, f32, f32),
    ) -> Self {
        Self {
            player,
            from: from.0,
            from_yaw: from.1,
            from_pitch: from.2,
            to: to.0,
            to_yaw: to.1,
            to_pitch: to.2,
            cancelled: false,
        }
    }
}

impl PlayerEvent for PlayerJumpEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
