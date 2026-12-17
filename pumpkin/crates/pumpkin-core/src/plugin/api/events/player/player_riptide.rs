use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::vector3::Vector3;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a trident with Riptide is about to carry a player away.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerRiptideEvent {
    pub player: Arc<Player>,
    pub item: ItemStack,
    pub velocity: Vector3<f64>,
}

impl PlayerEvent for PlayerRiptideEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
