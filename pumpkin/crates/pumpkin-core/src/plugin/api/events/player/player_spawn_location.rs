use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::vector3::Vector3;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;
use crate::world::World;

/// Fired when it is decided where a joining player appears.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerSpawnLocationEvent {
    pub player: Arc<Player>,
    pub spawn_pos: Vector3<f64>,
    pub world: Arc<World>,
    pub yaw: f32,
    pub pitch: f32,
}

impl PlayerEvent for PlayerSpawnLocationEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
