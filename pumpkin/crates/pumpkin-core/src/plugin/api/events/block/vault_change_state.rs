use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::entity::player::Player;
use crate::world::World;

/// Fired when a vault is about to change its state.
#[cancellable]
#[derive(Event, Clone)]
pub struct VaultChangeStateEvent {
    pub block_pos: BlockPos,
    pub world: Arc<World>,
    /// Who inserted the key, or the first player nearby of a vault that wakes up.
    pub player: Option<Arc<Player>>,
    pub old_state: &'static str,
    pub new_state: &'static str,
}
