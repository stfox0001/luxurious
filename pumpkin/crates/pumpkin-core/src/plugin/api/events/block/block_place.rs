use pumpkin_data::{Block, BlockStateId};
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::{Hand, math::position::BlockPos};
use std::sync::Arc;

use crate::entity::player::Player;

use super::BlockEvent;

/// An event that occurs when a block is placed.
///
/// This event contains information about the player placing the block, the block being placed,
/// the block being placed against, and whether the player can build.
#[cancellable]
#[derive(Event, Clone)]
pub struct BlockPlaceEvent {
    /// The player placing the block.
    pub player: Arc<Player>,

    /// The block that is being placed.
    pub block_placed: &'static Block,

    /// The state that is being placed.
    pub placed_state_id: BlockStateId,

    /// The block that the new block is being placed against.
    pub block_placed_against: &'static Block,

    /// The position of the block that the new block is being placed against.
    pub against_position: BlockPos,

    /// The hand that holds the block.
    pub hand: Hand,

    /// The position where the block is being placed.
    pub block_position: BlockPos,

    /// A boolean indicating whether the player can build.
    pub can_build: bool,
}

impl BlockPlaceEvent {
    #[must_use]
    pub const fn new(
        player: Arc<Player>,
        placed_state_id: BlockStateId,
        block_position: BlockPos,
        block_placed_against: &'static Block,
        against_position: BlockPos,
        hand: Hand,
        can_build: bool,
    ) -> Self {
        Self {
            player,
            block_placed: placed_state_id.to_block(),
            placed_state_id,
            block_placed_against,
            against_position,
            hand,
            block_position,
            can_build,
            cancelled: false,
        }
    }
}

impl BlockEvent for BlockPlaceEvent {
    fn get_block(&self) -> &Block {
        self.block_placed
    }
}
