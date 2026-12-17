use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use std::sync::Arc;

use crate::entity::player::Player;

/// Fired when two animals are about to have a child.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityBreedEvent {
    pub father_id: i32,
    pub mother_id: i32,
    pub child_id: i32,
    /// Who fed the mother, or else the father.
    pub breeder: Option<Arc<Player>>,
    /// What the mother was fed.
    pub bred_with: Option<ItemStack>,
    pub experience: i32,
}
