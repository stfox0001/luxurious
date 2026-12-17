use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;
use crate::world::World;

/// Fired when a player's respawn point is about to change.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerSpawnChangeEvent {
    pub player: Arc<Player>,
    pub spawn_world: Arc<World>,
    pub new_spawn: Option<BlockPos>,
    pub yaw: f32,
    pub pitch: f32,
    pub forced: bool,
    /// A name of Bukkit's `PlayerSpawnChangeEvent.Cause`.
    pub cause: &'static str,
    /// Whether the player is told about it.
    pub notify: bool,
}

impl PlayerEvent for PlayerSpawnChangeEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
