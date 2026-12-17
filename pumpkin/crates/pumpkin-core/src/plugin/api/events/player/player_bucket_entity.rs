use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// Fired when a player is about to catch an entity in a bucket.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerBucketEntityEvent {
    pub player: Arc<Player>,
    pub entity_id: i32,
    pub original_bucket: ItemStack,
    pub entity_bucket: ItemStack,
}

impl PlayerEvent for PlayerBucketEntityEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
