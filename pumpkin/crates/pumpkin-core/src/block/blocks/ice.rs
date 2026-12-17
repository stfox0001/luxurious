use std::sync::Arc;

use pumpkin_data::block_properties::NetherWartLikeProperties;
use pumpkin_data::dimension::Dimension;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockState, BlockStateId};
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;
use rand::RngExt;

use crate::block::{
    BlockBehaviour, BlockMetadata, BrokenArgs, OnNeighborUpdateArgs, OnScheduledTickArgs,
    PlacedArgs, RandomTickArgs,
};
use crate::world::World;

/// Vanilla (Paper) `IceBlock.melt`.
///
/// Ice becomes water (air where water evaporates) unless a
/// plugin cancels the `BlockFadeEvent`; water also tells the position itself and sends the
/// `block_destroy` game event (a sculk sensor hears ice melt).
pub fn melt(world: &Arc<World>, position: &BlockPos) {
    let evaporates = world.water_evaporates(position);
    let new_state = if evaporates {
        BlockStateId::AIR
    } else {
        Block::WATER.default_state.id
    };
    if world.may_fade(position, new_state) {
        world.set_block_state(position, new_state, BlockFlags::NOTIFY_ALL);
        if !evaporates {
            world.emit_game_event(GameEvent::BlockDestroy.name(), position.to_centered_f64());
        }
    }
}

/// Returns whether the frosted ice block at `pos` has fewer adjacent frosted ice blocks than `limit`.
pub fn fewer_neighbors_than(world: &World, pos: &BlockPos, limit: usize) -> bool {
    let mut count = 0;
    for dir in BlockDirection::all() {
        let neighbor_pos = pos.offset(dir.to_offset());
        if world.get_block(&neighbor_pos) == &Block::FROSTED_ICE {
            count += 1;
            if count >= limit {
                return false;
            }
        }
    }
    true
}

fn slightly_melt(world: &Arc<World>, pos: &BlockPos, block: &Block, age: u8) -> bool {
    if age < 3 {
        let mut new_props = NetherWartLikeProperties::default(block);
        new_props.r#age = age + 1;
        let new_state = new_props.to_state_id(block);
        if world.may_fade(pos, new_state) {
            world.set_block_state(pos, new_state, BlockFlags::NOTIFY_LISTENERS);
        }
        false
    } else {
        melt(world, pos);
        true
    }
}

pub struct IceBlock;

impl BlockMetadata for IceBlock {
    fn ids() -> Box<[BlockId]> {
        [BlockId::ICE].into()
    }
}

impl BlockBehaviour for IceBlock {
    fn broken(&self, args: BrokenArgs<'_>) {
        if args.player.gamemode.load() == GameMode::Creative {
            return;
        }
        // Vanilla 26.3 `IceBlock.playerDestroy`: the enchantment tag, then the block below by tag.
        let held_item = args.player.inventory().held_item();
        if !held_item.has_enchantment_tag(&tag::Enchantment::MINECRAFT_PREVENTS_ICE_MELTING) {
            if args.world.water_evaporates(args.position) {
                args.world.set_block_state(
                    args.position,
                    BlockStateId::AIR,
                    BlockFlags::NOTIFY_ALL,
                );
                return;
            }

            let below_pos = args.position.down();
            let (below_block, below_state_id) = args.world.get_block_and_state_id(&below_pos);
            let below_state = BlockState::from_id(below_state_id);
            if below_block.has_tag(&tag::Block::MINECRAFT_ICE_MELTS_WHEN_DESTROYED_ABOVE)
                || below_state.is_liquid()
            {
                args.world.set_block_state(
                    args.position,
                    Block::WATER.default_state.id,
                    BlockFlags::NOTIFY_ALL,
                );
            }
        }
    }

    fn random_tick(&self, args: RandomTickArgs<'_>) {
        let state = args.world.get_block_state(args.position);
        let block_light = args.world.get_block_light_level(args.position).unwrap_or(0);
        if block_light > (11u8.saturating_sub(state.opacity)) {
            melt(args.world, args.position);
        }
    }
}

pub struct FrostedIceBlock;

impl BlockMetadata for FrostedIceBlock {
    fn ids() -> Box<[BlockId]> {
        [BlockId::FROSTED_ICE].into()
    }
}

impl BlockBehaviour for FrostedIceBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        {
            let delay = rand::rng().random_range(60..=120);
            args.world
                .schedule_block_tick(args.block, *args.position, delay, TickPriority::Normal);
        }
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let should_check_melt = rand::rng().random_range(0..3) == 0
            || fewer_neighbors_than(args.world, args.position, 4);

        if should_check_melt {
            let state_id = args.world.get_block_state_id(args.position);
            let state = args.world.get_block_state(args.position);
            let props = NetherWartLikeProperties::from_state_id(state_id);
            let age = props.r#age;

            let brightness = if args.world.dimension == Dimension::THE_END {
                args.world.get_block_light_level(args.position).unwrap_or(0)
            } else {
                args.world.get_max_local_raw_brightness(args.position)
            };

            let threshold = 11u8.saturating_sub(age).saturating_sub(state.opacity);
            if brightness > threshold && slightly_melt(args.world, args.position, args.block, age) {
                for dir in BlockDirection::all() {
                    let neighbor_pos = args.position.offset(dir.to_offset());
                    let (neighbor_block, neighbor_state_id) =
                        args.world.get_block_and_state_id(&neighbor_pos);
                    if neighbor_block == &Block::FROSTED_ICE {
                        let neighbor_props =
                            NetherWartLikeProperties::from_state_id(neighbor_state_id);
                        if !slightly_melt(
                            args.world,
                            &neighbor_pos,
                            neighbor_block,
                            neighbor_props.r#age,
                        ) {
                            let delay = rand::rng().random_range(20..=40);
                            args.world.schedule_block_tick(
                                neighbor_block,
                                neighbor_pos,
                                delay,
                                TickPriority::Normal,
                            );
                        }
                    }
                }
                return;
            }
        }

        let delay = rand::rng().random_range(20..=40);
        args.world
            .schedule_block_tick(args.block, *args.position, delay, TickPriority::Normal);
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if args.source_block == &Block::FROSTED_ICE
            && fewer_neighbors_than(args.world, args.position, 2)
        {
            melt(args.world, args.position);
        }
    }

    fn broken(&self, args: BrokenArgs<'_>) {
        IceBlock.broken(args);
    }
}
