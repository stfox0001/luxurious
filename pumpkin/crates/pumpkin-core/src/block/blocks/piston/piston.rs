use std::sync::Arc;

use crate::block::entities::{has_block_block_entity, piston::PistonBlockEntity};
use crate::entity::EntityBase;
use pumpkin_data::BlockId;
use pumpkin_data::{
    Block, BlockDirection, BlockState, BlockStateId, FacingExt,
    block_properties::{MovingPistonLikeProperties, PistonHeadLikeProperties, PistonType},
    block_state::PistonBehavior,
    fluid::Fluid,
    sound::{Sound, SoundCategory},
};
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;
use rand::RngExt;
use rustc_hash::FxHashMap;

use crate::{
    block::{
        BlockBehaviour, BlockMetadata, OnNeighborUpdateArgs, OnPlaceArgs, OnSyncedBlockEventArgs,
        PathComputationType, PlacedArgs, blocks::redstone::is_emitting_redstone_power,
    },
    plugin::api::events::block::block_piston::{BlockPistonExtendEvent, BlockPistonRetractEvent},
    world::World,
};

use super::PistonHandler;

pub(crate) type PistonProps = pumpkin_data::block_properties::StickyPistonLikeProperties;

pub struct PistonBlock;

impl BlockMetadata for PistonBlock {
    fn ids() -> Box<[BlockId]> {
        [Block::PISTON.id, Block::STICKY_PISTON.id].into()
    }
}

impl PistonBlock {
    /// Vanilla `PistonBaseBlock.isPushable`.
    #[must_use]
    pub fn is_movable(
        world: &World,
        pos: &BlockPos,
        block: &Block,
        state: &BlockState,
        dir: BlockDirection,
        can_break: bool,
        piston_dir: BlockDirection,
    ) -> bool {
        if !world.is_in_height_limit(pos.0.y) {
            return false;
        }
        let target = pos.offset(dir.to_offset());
        {
            let border = world
                .worldborder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !border.contains_block(pos.0.x, pos.0.z)
                || !border.contains_block(target.0.x, target.0.z)
            {
                return false;
            }
        }
        if state.is_air() {
            return true;
        }
        if !world.is_in_height_limit(target.0.y) {
            return false;
        }
        if block == &Block::PISTON || block == &Block::STICKY_PISTON {
            return !PistonProps::from_state_id(state.id).extended;
        }
        #[expect(clippy::float_cmp)]
        if state.hardness == -1.0 {
            return false;
        }
        match state.piston_behavior {
            PistonBehavior::Destroy => return can_break,
            PistonBehavior::Block => return false,
            PistonBehavior::PushOnly => return dir == piston_dir,
            _ => {}
        }
        !has_block_block_entity(state)
    }
}

impl BlockBehaviour for PistonBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let mut props = PistonProps::default(args.block);
        props.extended = false;
        props.facing = args.player.get_entity().get_facing().opposite();
        props.to_state_id(args.block)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if Block::from_state_id(args.old_state_id) != args.block
            && args.world.get_block_entity(args.position).is_none()
        {
            try_move(args.world, args.block, args.position);
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        try_move(args.world, args.block, args.position);
    }

    fn on_synced_block_event(&self, args: OnSyncedBlockEventArgs<'_>) -> bool {
        let block_id = args.block.id;
        let block = Block::from_id(block_id);
        Self::handle_synced_block_event(block, args.world, args.position, args.r#type, args.data)
    }

    fn is_pathfindable(&self, _state: &BlockState, _computation_type: PathComputationType) -> bool {
        false
    }
}

impl PistonBlock {
    /// Vanilla `PistonBaseBlock.triggerEvent`.
    #[expect(clippy::too_many_lines)]
    fn handle_synced_block_event(
        block: &Block,
        world: &Arc<World>,
        pos: &BlockPos,
        r#type: u8,
        data: u8,
    ) -> bool {
        let state = world.get_block_state(pos);
        let props = PistonProps::from_state_id(state.id);
        let dir = props.facing.to_block_direction();
        let sticky = block == &Block::STICKY_PISTON;
        let extended_state = {
            let mut props = props;
            props.extended = true;
            props.to_state_id(block)
        };

        let should_extend = should_extend(world, pos, dir);
        if should_extend && (r#type == 1 || r#type == 2) {
            world.set_block_state(pos, extended_state, BlockFlags::NOTIFY_LISTENERS);
            return false;
        }
        if !should_extend && r#type == 0 {
            return false;
        }

        if r#type == 0 {
            if !move_piston(world, dir, pos, true, sticky) {
                return false;
            }
            world.set_block_state(
                pos,
                extended_state,
                BlockFlags::NOTIFY_ALL | BlockFlags::MOVED,
            );
            let pitch = rand::rng().random_range(0.6f32..0.85);
            world.play_sound_fine(
                Sound::BlockPistonExtend,
                SoundCategory::Blocks,
                &pos.to_centered_f64(),
                0.5,
                pitch,
            );
            world.emit_game_event(
                pumpkin_data::game_event::GameEvent::BlockActivate.name(),
                pos.to_centered_f64(),
            );
            return true;
        }
        if r#type != 1 && r#type != 2 {
            return true;
        }

        let head_pos = pos.offset(dir.to_offset());
        if let Some(block_entity) = world.get_block_entity(&head_pos)
            && let Some(piston) = block_entity.as_any().downcast_ref::<PistonBlockEntity>()
        {
            piston.finish(world);
        }

        // Paper asks before a retraction that pulls nothing changes the piston. A sticky piston
        // that pulls asks in `move_piston`, where the blocks are known.
        if !sticky && empty_retract_cancelled(world, pos, dir) {
            return false;
        }

        let mut base_props = PistonProps::default(block);
        base_props.facing = BlockDirection::by_index((data & 7) as usize)
            .unwrap_or(BlockDirection::North)
            .to_facing();
        let moving_state = moving_piston_state(dir, piston_type(sticky));
        world.set_block_state(
            pos,
            moving_state,
            BlockFlags::UPDATE_KNOWN_SHAPE | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK,
        );
        world.add_block_entity(Arc::new(PistonBlockEntity::new(
            *pos,
            BlockState::from_id(base_props.to_state_id(block)),
            dir,
            false,
            true,
        )));
        world.update_neighbors_at(pos, &Block::MOVING_PISTON, None);
        // Vanilla `movingPistonState.updateNeighbourShapes(level, pos, 2)`.
        world.block_registry.update_neighbors(
            world,
            pos,
            moving_state,
            BlockFlags::NOTIFY_LISTENERS,
        );

        if sticky {
            let pull_pos = pos.offset_dir(dir.to_offset(), 2);
            let (pull_block, pull_state) = world.get_block_and_state(&pull_pos);
            if pull_block == &Block::MOVING_PISTON
                && let Some(entity) = world.get_block_entity(&pull_pos)
                && let Some(piston) = entity.as_any().downcast_ref::<PistonBlockEntity>()
                && piston.facing == dir
                && piston.extending
            {
                piston.finish(world);
            } else if r#type == 1
                && !pull_state.is_air()
                && Self::is_movable(
                    world,
                    &pull_pos,
                    pull_block,
                    pull_state,
                    dir.opposite(),
                    false,
                    dir,
                )
                && (pull_state.piston_behavior == PistonBehavior::Normal
                    || pull_block == &Block::PISTON
                    || pull_block == &Block::STICKY_PISTON)
            {
                move_piston(world, dir, pos, false, sticky);
            } else {
                if r#type == 1 && pull_state.is_air() && empty_retract_cancelled(world, pos, dir) {
                    return false;
                }
                remove_block(world, &head_pos);
            }
        } else {
            remove_block(world, &head_pos);
        }
        let pitch = rand::rng().random_range(0.6f32..0.75);
        world.play_sound_fine(
            Sound::BlockPistonContract,
            SoundCategory::Blocks,
            &pos.to_centered_f64(),
            0.5,
            pitch,
        );
        world.emit_game_event(
            pumpkin_data::game_event::GameEvent::BlockDeactivate.name(),
            pos.to_centered_f64(),
        );
        true
    }
}

const fn piston_type(sticky: bool) -> PistonType {
    if sticky {
        PistonType::Sticky
    } else {
        PistonType::Normal
    }
}

fn moving_piston_state(dir: BlockDirection, r#type: PistonType) -> BlockStateId {
    let mut props = MovingPistonLikeProperties::default(&Block::MOVING_PISTON);
    props.facing = dir.to_facing();
    props.r#type = r#type;
    props.to_state_id(&Block::MOVING_PISTON)
}

/// Vanilla `Level.removeBlock`: the fluid of the block stays.
fn remove_block(world: &Arc<World>, pos: &BlockPos) {
    let replacement = Fluid::fluid_state_of(world.get_block_state_id(pos))
        .1
        .block_state_id;
    world.set_block_state(pos, replacement, BlockFlags::NOTIFY_ALL);
}

/// Whether a plugin forbids a retraction that moves no blocks.
fn empty_retract_cancelled(world: &Arc<World>, pos: &BlockPos, facing: BlockDirection) -> bool {
    world.cancelled_by_plugin(|| {
        BlockPistonRetractEvent::new(world.clone(), Vec::new(), *pos, format!("{facing:?}"))
    })
}

/// Whether a plugin forbids the piston at `pos` to move `moved` and to break `broken`.
fn move_cancelled(
    world: &Arc<World>,
    pos: &BlockPos,
    extend: bool,
    direction: BlockDirection,
    moved: &[BlockPos],
    broken: &[BlockPos],
) -> bool {
    let blocks = || [moved, broken].concat();
    let direction_name = || format!("{direction:?}");
    let cancelled = if extend {
        world.cancelled_by_plugin(|| {
            BlockPistonExtendEvent::new(world.clone(), blocks(), *pos, direction_name())
        })
    } else {
        world.cancelled_by_plugin(|| {
            BlockPistonRetractEvent::new(world.clone(), blocks(), *pos, direction_name())
        })
    };
    if cancelled {
        // Clients that run the piston event themselves need the real blocks back.
        let resend = |pos| world.register_block_change(pos, world.get_block_state_id(&pos));
        for &pos in broken {
            resend(pos);
        }
        for &pos in moved {
            resend(pos);
            resend(pos.offset(direction.to_offset()));
        }
    }
    cancelled
}

fn should_extend(world: &World, block_pos: &BlockPos, piston_dir: BlockDirection) -> bool {
    for dir in BlockDirection::all() {
        let neighbor_pos = block_pos.offset(dir.to_offset());
        let (block, state) = world.get_block_and_state(&neighbor_pos);
        // Pistons can't be powered from the same direction as they are facing
        if dir == piston_dir || !is_emitting_redstone_power(block, state, world, &neighbor_pos, dir)
        {
            continue;
        }
        return true;
    }
    for dir in BlockDirection::all() {
        let neighbor_pos = block_pos.up().offset(dir.to_offset());
        let (block, state) = world.get_block_and_state(&neighbor_pos);
        if dir == BlockDirection::Down
            || !is_emitting_redstone_power(block, state, world, &neighbor_pos, dir)
        {
            continue;
        }
        return true;
    }
    false
}

pub fn try_move(world: &Arc<World>, _block: &Block, block_pos: &BlockPos) {
    let state = world.get_block_state(block_pos);
    let props = PistonProps::from_state_id(state.id);
    let dir = props.facing.to_block_direction();
    let should_extent = should_extend(world, block_pos, dir);

    if should_extent && !props.extended {
        if PistonHandler::new(world, *block_pos, dir, true).calculate_push() {
            world.add_synced_block_event(*block_pos, 0, dir.to_index());
        }
    } else if !should_extent && props.extended {
        let new_pos = block_pos.offset_dir(dir.to_offset(), 2);
        let (new_block, new_state) = world.get_block_and_state_id(&new_pos);
        let mut r#type = 1;

        if new_block == &Block::MOVING_PISTON {
            let new_props = MovingPistonLikeProperties::from_state_id(new_state);
            if new_props.facing == props.facing
                && let Some(entity) = world.get_block_entity(&new_pos)
            {
                let Some(piston) = entity.as_any().downcast_ref::<PistonBlockEntity>() else {
                    return;
                };
                // The block is still on its way: a sticky piston leaves it behind.
                if piston.extending
                    && (piston.last_progress.load() < 0.5
                        || piston.ticked_at(world.get_world_age())
                        || world.is_handling_tick())
                {
                    r#type = 2;
                }
            }
        }
        world.add_synced_block_event(*block_pos, r#type, dir.to_index());
    }
}

/// The order Java's `HashMap` (`deleteAfterMove`) returns these positions in.
///
/// The positions are added in the order given. Removing keys keeps the order of the others in
/// list bins, and a tree bin would need 11 of the at most 12 pushed positions in one bin.
#[must_use]
pub fn java_hash_map_order(positions: &[BlockPos]) -> Vec<BlockPos> {
    pumpkin_util::java_hash::hash_set_order(positions)
}

/// Vanilla `PistonBaseBlock.moveBlocks`.
///
/// The states of the moved blocks are taken before anything changes. Placing the moving
/// blocks updates the shapes around them, so a moved block can break or ignite at its old place
/// and still arrive at the new one. TNT, carpet and rail duplicators depend on that.
#[expect(clippy::too_many_lines)]
fn move_piston(
    world: &Arc<World>,
    dir: BlockDirection,
    block_pos: &BlockPos,
    extend: bool,
    sticky: bool,
) -> bool {
    const PLACE_MOVING: BlockFlags =
        BlockFlags::MOVED.union(BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK);

    let head_pos = block_pos.offset(dir.to_offset());
    if !extend && world.get_block(&head_pos) == &Block::PISTON_HEAD {
        world.set_block_state(
            &head_pos,
            Block::AIR.default_state.id,
            BlockFlags::UPDATE_KNOWN_SHAPE | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK,
        );
    }
    let mut handler = PistonHandler::new(world, *block_pos, dir, extend);
    if !handler.calculate_push() {
        return false;
    }
    let to_push = handler.moved_blocks;
    let to_destroy = handler.broken_blocks;
    let pushed_states: Vec<BlockStateId> = to_push
        .iter()
        .map(|pos| world.get_block_state_id(pos))
        .collect();
    let mut delete_after_move: FxHashMap<BlockPos, BlockStateId> = to_push
        .iter()
        .copied()
        .zip(pushed_states.iter().copied())
        .collect();

    let push_direction = if extend { dir } else { dir.opposite() };
    if move_cancelled(
        world,
        block_pos,
        extend,
        push_direction,
        &to_push,
        &to_destroy,
    ) {
        return false;
    }

    let mut destroyed_states = Vec::with_capacity(to_destroy.len());
    for pos in to_destroy.iter().rev() {
        let (block, state) = world.get_block_and_state(pos);
        let params = crate::world::loot::LootContextParameters {
            world: Some(world),
            block_state: Some(state),
            position: Some(pos.to_f64()),
            ..Default::default()
        };
        crate::block::drop_loot(world, block, pos, true, &params);
        world.set_block_state(
            pos,
            Block::AIR.default_state.id,
            BlockFlags::NOTIFY_LISTENERS | BlockFlags::UPDATE_KNOWN_SHAPE,
        );
        world.emit_game_event(
            pumpkin_data::game_event::GameEvent::BlockDestroy.name(),
            pos.to_centered_f64(),
        );
        destroyed_states.push(state.id);
    }

    let moving_state = moving_piston_state(dir, PistonType::Normal);
    let mut old_blocks = Vec::with_capacity(to_push.len());
    for (old_pos, pushed_state) in to_push.iter().zip(&pushed_states).rev() {
        old_blocks.push(world.get_block(old_pos));
        let target_pos = old_pos.offset(push_direction.to_offset());
        delete_after_move.remove(&target_pos);
        world.set_block_state(&target_pos, moving_state, PLACE_MOVING);
        world.add_block_entity(Arc::new(PistonBlockEntity::new(
            target_pos,
            BlockState::from_id(*pushed_state),
            dir,
            extend,
            false,
        )));
    }

    if extend {
        let mut head_props = PistonHeadLikeProperties::default(&Block::PISTON_HEAD);
        head_props.facing = dir.to_facing();
        head_props.r#type = piston_type(sticky);
        delete_after_move.remove(&head_pos);
        world.set_block_state(
            &head_pos,
            moving_piston_state(dir, piston_type(sticky)),
            PLACE_MOVING,
        );
        world.add_block_entity(Arc::new(PistonBlockEntity::new(
            head_pos,
            BlockState::from_id(head_props.to_state_id(&Block::PISTON_HEAD)),
            dir,
            true,
            true,
        )));
    }

    let air_state = Block::AIR.default_state.id;
    let left_positions: Vec<BlockPos> = java_hash_map_order(&to_push)
        .into_iter()
        .filter(|pos| delete_after_move.contains_key(pos))
        .collect();
    for pos in &left_positions {
        world.set_block_state(
            pos,
            air_state,
            BlockFlags::NOTIFY_LISTENERS | BlockFlags::UPDATE_KNOWN_SHAPE | BlockFlags::MOVED,
        );
    }
    let update_indirect_shapes = |pos: &BlockPos, state: BlockStateId| {
        world.block_registry.prepare(
            world,
            pos,
            Block::from_state_id(state),
            state,
            BlockFlags::NOTIFY_LISTENERS,
        );
    };
    for pos in &left_positions {
        update_indirect_shapes(pos, delete_after_move[pos]);
        // Vanilla `air.updateNeighbourShapes(level, pos, 2)`.
        world
            .block_registry
            .update_neighbors(world, pos, air_state, BlockFlags::NOTIFY_LISTENERS);
        update_indirect_shapes(pos, air_state);
    }

    for (pos, &state) in to_destroy.iter().rev().zip(&destroyed_states) {
        let block = Block::from_state_id(state);
        world.block_registry.on_state_replaced(
            world,
            block,
            pos,
            state,
            false,
            BlockFlags::NOTIFY_ALL,
        );
        update_indirect_shapes(pos, state);
        world.update_neighbors_at(pos, block, None);
    }
    for (pos, old_block) in to_push.iter().rev().zip(old_blocks) {
        world.update_neighbors_at(pos, old_block, None);
    }
    if extend {
        world.update_neighbors_at(&head_pos, &Block::PISTON_HEAD, None);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn left_positions_follow_java_hash_map_order() {
        // `HashMap` buckets are 13, 12 and 14 for these positions.
        let positions = [
            BlockPos::new(0, 100, 1),
            BlockPos::new(-1, 100, 1),
            BlockPos::new(1, 100, 1),
        ];
        let [a, b, c] = positions;
        assert_eq!(java_hash_map_order(&positions), [b, a, c]);
    }
}
