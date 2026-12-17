use pumpkin_data::BlockStateId;
use pumpkin_macros::{Event, cancellable};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::entity::player::Player;
use crate::world::World;

/// An event that occurs after a player broke a block, before the items it left appear.
#[cancellable]
#[derive(Event, Clone)]
pub struct BlockDropItemEvent {
    pub world: Arc<World>,
    pub block_pos: BlockPos,
    pub player: Arc<Player>,
    /// The block that was broken.
    pub old_state: BlockStateId,
    /// Its block entity as it was saved before.
    pub block_entity: Option<NbtCompound>,
    /// The item entities, the contents of a container and what popped off beside it included. Those taken out never appear.
    pub items: Vec<i32>,
}
