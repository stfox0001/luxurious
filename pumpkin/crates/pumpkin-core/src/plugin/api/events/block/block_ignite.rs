use crate::entity::player::Player;
use crate::world::World;
use pumpkin_data::Block;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// What set a block on fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgniteCause {
    Lava,
    FlintAndSteel,
    Spread,
    Lightning,
    Fireball,
    Explosion,
}

/// An event that occurs when a block ignites.
#[cancellable]
#[derive(Event, Clone)]
pub struct BlockIgniteEvent {
    /// The world the block is in.
    pub world: Arc<World>,

    /// The position of the ignited block.
    pub block_pos: BlockPos,

    /// The block that ignited this block.
    pub igniting_block: &'static Block,

    /// The position of the block that ignited this block, if a block did.
    pub igniting_block_pos: Option<BlockPos>,

    /// What ignited the block.
    pub cause: IgniteCause,

    /// The ID of the entity that ignited the block, if any.
    pub entity_id: Option<i32>,

    /// The player that ignited the block, if any.
    pub player: Option<Arc<Player>>,
}

impl BlockIgniteEvent {
    /// A block that was ignited by the block at `source`.
    #[must_use]
    pub fn by_block(
        world: Arc<World>,
        block_pos: BlockPos,
        source: BlockPos,
        cause: IgniteCause,
    ) -> Self {
        Self {
            igniting_block: world.get_block(&source),
            world,
            block_pos,
            igniting_block_pos: Some(source),
            cause,
            entity_id: None,
            player: None,
            cancelled: false,
        }
    }

    /// A block that was ignited by an entity.
    #[must_use]
    pub const fn by_entity(
        world: Arc<World>,
        block_pos: BlockPos,
        entity_id: i32,
        cause: IgniteCause,
    ) -> Self {
        Self {
            world,
            block_pos,
            igniting_block: &Block::FIRE,
            igniting_block_pos: None,
            cause,
            entity_id: Some(entity_id),
            player: None,
            cancelled: false,
        }
    }

    /// A block that was ignited by an explosion, of an entity if it has an ID.
    #[must_use]
    pub const fn by_explosion(
        world: Arc<World>,
        block_pos: BlockPos,
        entity_id: Option<i32>,
    ) -> Self {
        Self {
            world,
            block_pos,
            igniting_block: &Block::FIRE,
            igniting_block_pos: None,
            cause: IgniteCause::Explosion,
            entity_id,
            player: None,
            cancelled: false,
        }
    }

    /// A block that was ignited by a player.
    #[must_use]
    pub fn by_player(
        world: Arc<World>,
        block_pos: BlockPos,
        player: &Player,
        cause: IgniteCause,
    ) -> Self {
        let player_arc = world.get_player_by_uuid(player.gameprofile.id);
        Self {
            player: player_arc,
            ..Self::by_entity(world, block_pos, player.entity_id(), cause)
        }
    }
}
