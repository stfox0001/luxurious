//! Vanilla 26.3 `EndPlatformFeature.createEndPlatform(level, origin, dropResources, entity)`.
//!
//! An entity entering the End through an end portal (`EndPortalBlock.getPortalDestination`)
//! calls it with `dropResources = true`: every block of the 5x5 platform that is not already
//! obsidian (floor, `dy == -1`) or air (`dy` 0..=2) is first destroyed with drops
//! (`Level.destroyBlock(pos, true)`), then set with flags 3. Obsidian platform farms rely on
//! the drops.

use std::sync::Arc;

use pumpkin_data::game_event::GameEvent;
use pumpkin_data::{Block, BlockStateId};
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use crate::world::World;

/// The blocks that have to change, in vanilla order (`dz`, then `dx`, then `dy`).
pub(super) fn platform_changes(world: &World, origin: BlockPos) -> Vec<(BlockPos, BlockStateId)> {
    let mut changes = Vec::new();
    for dz in -2..=2 {
        for dx in -2..=2 {
            for dy in -1..3 {
                let block = if dy == -1 {
                    &Block::OBSIDIAN
                } else {
                    &Block::AIR
                };
                let pos = origin.add(dx, dy, dz);
                if world.get_block(&pos) != block {
                    changes.push((pos, block.default_state.id));
                }
            }
        }
    }
    changes
}

/// Places the platform blocks (after the `PortalCreateEvent`), as Paper's
/// `blockList.placeBlocks(state -> level.destroyBlock(pos, true))`: each block is destroyed
/// with its drops, then the new state is set with `UPDATE_ALL`.
pub(super) fn place_platform(world: &Arc<World>, blocks: Vec<(BlockPos, BlockStateId)>) {
    for (pos, state_id) in blocks {
        let before = world.get_block_state_id(&pos);
        // Level.destroyBlock emits BLOCK_DESTROY (no breaker) only when its setBlock changed
        // the block: a water source stays the same state and emits nothing.
        if world.break_block_naturally(&pos, None, true, BlockFlags::NOTIFY_ALL)
            && world.get_block_state_id(&pos) != before
        {
            world.emit_game_event(GameEvent::BlockDestroy.name(), pos.to_centered_f64());
        }
        world.set_block_state(&pos, state_id, BlockFlags::NOTIFY_ALL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::item::ItemEntity;
    use pumpkin_data::dimension::Dimension;
    use pumpkin_data::item::Item;
    use pumpkin_util::math::vector2::Vector2;

    fn count_items(world: &World, item: &'static Item) -> usize {
        world
            .entities
            .load()
            .iter()
            .filter_map(|entity| entity.cast_any().downcast_ref::<ItemEntity>())
            .map(|entity| {
                let stack = entity.get_item_stack().lock().unwrap();
                if stack.item == item {
                    usize::from(stack.item_count)
                } else {
                    0
                }
            })
            .sum()
    }

    /// VC-9: the end platform destroys the blocks in its way with drops.
    #[tokio::test(flavor = "multi_thread")]
    async fn end_platform_drops_the_blocks_it_clears() {
        let folder = tempfile::tempdir().expect("temp dir");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("server");
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        for cx in 5..=7 {
            for cz in -1..=0 {
                let chunk = Vector2::new(cx, cz);
                world
                    .level
                    .loaded_chunks
                    .insert(chunk, pumpkin_world::chunk::ChunkData::empty_sync(cx, cz));
            }
        }
        let origin = BlockPos::new(100, 49, 0);
        let flags = BlockFlags::NOTIFY_LISTENERS | BlockFlags::SKIP_DROPS;
        world.set_block_state(
            &BlockPos::new(101, 50, 0),
            Block::COBBLESTONE.default_state.id,
            flags,
        );
        world.set_block_state(
            &BlockPos::new(99, 48, 1),
            Block::DIRT.default_state.id,
            flags,
        );
        // Already obsidian: kept, never dropped.
        world.set_block_state(
            &BlockPos::new(100, 48, 0),
            Block::OBSIDIAN.default_state.id,
            flags,
        );

        let changes = platform_changes(&world, origin);
        // 25 floor blocks minus the one already obsidian, plus the cobblestone above.
        assert_eq!(changes.len(), 25);
        place_platform(&world, changes);

        for dz in -2..=2 {
            for dx in -2..=2 {
                assert_eq!(world.get_block(&origin.add(dx, -1, dz)), &Block::OBSIDIAN);
                for dy in 0..3 {
                    assert_eq!(world.get_block(&origin.add(dx, dy, dz)), &Block::AIR);
                }
            }
        }
        assert_eq!(count_items(&world, &Item::COBBLESTONE), 1);
        assert_eq!(count_items(&world, &Item::DIRT), 1);
        assert_eq!(count_items(&world, &Item::OBSIDIAN), 0);
        assert!(platform_changes(&world, origin).is_empty());
        server.shutdown().await;
    }

    struct Listener<F>(F);

    impl<E: crate::plugin::Payload, F: Fn(&mut E) + Send + Sync> crate::plugin::EventRwHandler<E>
        for Listener<F>
    {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<crate::server::Server>,
            event: &'a mut E,
        ) -> crate::plugin::BoxFuture<'a, ()> {
            Box::pin(async move { (self.0)(event) })
        }
    }

    /// VC-9: `Level.destroyBlock` emits `BLOCK_DESTROY` for every block it really changes
    /// (sculk sensors near the platform hear it), but not for air or a water source, whose
    /// legacy block is the same state.
    #[tokio::test(flavor = "multi_thread")]
    async fn end_platform_destroy_emits_block_destroy_game_events() {
        use crate::plugin::api::events::{EventPriority, world::generic_game::GenericGameEvent};
        use std::sync::Mutex;

        let folder = tempfile::tempdir().expect("temp dir");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("server");
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        for cx in 5..=7 {
            for cz in -1..=0 {
                let chunk = Vector2::new(cx, cz);
                world
                    .level
                    .loaded_chunks
                    .insert(chunk, pumpkin_world::chunk::ChunkData::empty_sync(cx, cz));
            }
        }
        let origin = BlockPos::new(100, 49, 0);
        let flags = BlockFlags::NOTIFY_LISTENERS | BlockFlags::SKIP_DROPS;
        let stone = BlockPos::new(98, 51, -2);
        let floor = BlockPos::new(102, 48, 2);
        let water = BlockPos::new(100, 50, 0);
        world.set_block_state(&stone, Block::STONE.default_state.id, flags);
        world.set_block_state(&floor, Block::DIRT.default_state.id, flags);
        world.set_block_state(&water, Block::WATER.default_state.id, flags);

        let seen = Arc::new(Mutex::new(Vec::new()));
        server.plugin_manager.register_blocking(
            Arc::new(Listener({
                let seen = seen.clone();
                move |event: &mut GenericGameEvent| {
                    if matches!(
                        GameEvent::from_name(&event.event_key),
                        Some(GameEvent::BlockDestroy)
                    ) {
                        seen.lock().unwrap().push(event.position);
                    }
                }
            })),
            EventPriority::Normal,
            None,
        );

        place_platform(&world, platform_changes(&world, origin));

        // Vanilla order: dz, then dx, then dy.
        assert_eq!(
            *seen.lock().unwrap(),
            vec![stone.to_centered_f64(), floor.to_centered_f64()]
        );
        // Stone dropped without a tool: its loot table gives cobblestone.
        assert_eq!(count_items(&world, &Item::COBBLESTONE), 1);
        assert_eq!(world.get_block(&water), &Block::AIR);
        server.shutdown().await;
    }
}
