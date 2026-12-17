use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;
use crate::world::World;

/// Fired when a portal is about to take a player to another world.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerPortalEvent {
    pub player: Arc<Player>,
    pub from_pos: BlockPos,
    /// `NETHER_PORTAL` or `END_PORTAL`.
    pub cause: &'static str,
    pub to_world: Arc<World>,
    /// Around here the other portal is looked for; the end portal leads to exactly this place.
    pub to_position: Vector3<f64>,
    pub yaw: f32,
    pub pitch: f32,
    pub search_radius: i32,
    pub can_create_portal: bool,
    pub creation_radius: i32,
}

impl PlayerEvent for PlayerPortalEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
