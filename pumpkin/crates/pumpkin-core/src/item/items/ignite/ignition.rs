use crate::block::blocks::fire::FireBlockBase;
use crate::block::blocks::fire::fire::FireBlock;
use crate::entity::player::Player;
use crate::item::block_change::ask_block_place;
use crate::plugin::api::events::block::block_ignite::BlockIgniteEvent;
use crate::world::World;
use pumpkin_data::tag::Taggable;
use pumpkin_data::{Block, BlockStateId, tag};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

pub struct Ignition;

/// The outcome of [`Ignition::ignite_block`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IgnitionResult {
    Ignited,
    /// A plugin cancelled the ignition.
    Cancelled,
    /// A plugin forbade to place the fire. Unlike a cancelled ignition, this costs nothing.
    NotPlaced,
    /// Nothing here can burn.
    Impossible,
}

impl Ignition {
    /// Lights `block` at `location` itself if it can be lit (campfires, candles, candle
    /// cakes), otherwise places a fire block at `fire_pos`. `event` describes the ignition of
    /// a position to plugins.
    ///
    /// A `player` also needs the permission to place the lit block.
    pub fn ignite_block<F, E>(
        ignite_logic: F,
        event: E,
        player: Option<&Player>,
        world: &Arc<World>,
        location: BlockPos,
        fire_pos: BlockPos,
        block: &Block,
    ) -> IgnitionResult
    where
        F: FnOnce(Arc<World>, BlockPos, BlockStateId),
        E: FnOnce(Arc<World>, BlockPos) -> BlockIgniteEvent,
    {
        let fire_block = FireBlockBase::get_fire_type(world, &fire_pos);

        let state_id = world.get_block_state_id(&location);

        let (pos, new_state_id) = if let Some(lit_state_id) = can_be_lit(block, state_id) {
            (location, lit_state_id)
        } else if FireBlockBase::can_place_at(world, &fire_pos) {
            (
                fire_pos,
                FireBlock.get_state_for_position(world, &fire_block, &fire_pos),
            )
        } else {
            return IgnitionResult::Impossible;
        };

        if world.cancelled_by_plugin(|| event(world.clone(), pos)) {
            return IgnitionResult::Cancelled;
        }
        let new_state_id = match player {
            Some(player) => {
                let hand = player.clicked_hand();
                let Some(state) = ask_block_place(player, pos, new_state_id, location, hand) else {
                    return IgnitionResult::NotPlaced;
                };
                state
            }
            None => new_state_id,
        };
        ignite_logic(world.clone(), pos, new_state_id);
        IgnitionResult::Ignited
    }
}

fn can_be_lit(block: &Block, state_id: BlockStateId) -> Option<BlockStateId> {
    // Vanilla only lights the clicked block itself for campfires, candles and candle cakes.
    // See `CampfireBlock::canLight`, `CandleBlock::canLight` and `CandleCakeBlock::canLight`.
    // Everything else that merely carries a `lit` property (furnaces, redstone lamps, copper
    // bulbs, ...) must fall through to placing a fire block instead.
    if !block.has_tag(&tag::Block::MINECRAFT_CAMPFIRES)
        && !block.has_tag(&tag::Block::MINECRAFT_CANDLES)
        && !block.has_tag(&tag::Block::MINECRAFT_CANDLE_CAKES)
    {
        return None;
    }

    if state_id.is_waterlogged()
        || block.get_property(state_id, pumpkin_data::PropertyKey::Lit)
            != Some(pumpkin_data::Property::Lit(false))
    {
        return None;
    }
    block.with_property(state_id, pumpkin_data::Property::Lit(true))
}
