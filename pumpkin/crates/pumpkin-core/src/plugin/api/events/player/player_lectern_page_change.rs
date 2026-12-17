use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use super::PlayerEvent;
use crate::entity::player::Player;

/// An event that occurs when a player turns the page of the book in a lectern.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerLecternPageChangeEvent {
    /// The player turning the page.
    pub player: Arc<Player>,

    /// The position of the lectern.
    pub block_pos: BlockPos,

    /// The book item stack.
    pub book: ItemStack,

    /// The page shown before.
    pub old_page: i32,

    /// The page to show.
    pub new_page: i32,

    /// Whether the player turns to the next page, not to the previous one.
    pub forward: bool,
}

impl PlayerEvent for PlayerLecternPageChangeEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
