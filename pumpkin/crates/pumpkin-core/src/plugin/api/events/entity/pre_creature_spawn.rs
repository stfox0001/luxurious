use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use std::sync::Arc;

use crate::entity::player::Player;
use crate::world::World;

/// Fired before a mob is created for natural spawning, by a spawner, or as a phantom over a player.
#[cancellable]
#[derive(Event, Clone)]
pub struct PreCreatureSpawnEvent {
    pub world: Arc<World>,
    pub position: Vector3<f64>,
    pub entity_type: String,
    pub spawn_reason: &'static str,
    pub spawner_pos: Option<BlockPos>,
    /// The sleepless player a phantom is for.
    pub player: Option<Arc<Player>>,
    /// Gives up the rest of the group as well when the event is cancelled.
    pub abort: bool,
}
