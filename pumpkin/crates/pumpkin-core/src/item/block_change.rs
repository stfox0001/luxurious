//! What plugins are asked before a player's item changes a block.

use std::sync::Arc;

use pumpkin_data::{BlockDirection, BlockStateId, item_stack::ItemStack};
use pumpkin_util::{Hand, math::position::BlockPos};
use pumpkin_world::world::BlockFlags;

use crate::{
    block::registry::BlockActionResult,
    entity::{EntityBase, player::Player},
    plugin::api::events::{
        block::block_place::BlockPlaceEvent,
        entity::{entity_change_block::EntityChangeBlockEvent, entity_place::EntityPlaceEvent},
    },
};

/// Asks `BlockPlaceEvent` about `new_state` at `position` after a click on `clicked`, and returns
/// the state that goes there: a plugin can set another one during the event.
///
/// If a plugin objects, the client gets its real inventory back and the result is `None`.
pub fn ask_block_place(
    player: &Player,
    position: BlockPos,
    new_state: BlockStateId,
    clicked: BlockPos,
    hand: Hand,
) -> Option<BlockStateId> {
    let world = player.world();
    let replaced = world.get_block_state_id(&position);
    let event = world
        .get_player_by_uuid(player.gameprofile.id)
        .and_then(|player| {
            world.plugin_event(|| {
                BlockPlaceEvent::new(
                    player,
                    new_state,
                    position,
                    world.get_block(&clicked),
                    clicked,
                    hand,
                    true,
                )
            })
        });
    let Some(event) = event else {
        return Some(new_state);
    };
    if event.cancelled || !event.can_build {
        // A block that a plugin set here during the event goes as well.
        if world.get_block_state_id(&position) != replaced {
            world.set_block_state(&position, replaced, BlockFlags::NOTIFY_ALL);
        }
        player.resend_inventory();
        return None;
    }
    Some(event.placed_state_id)
}

/// Asks plugins about an item that turns the block at `position` into `new_state`, and takes what
/// that costs off `item` with `pay`. Returns the state to place.
///
/// If a plugin objects, the item is as before and the error is the result of the use.
pub fn ask_block_transform(
    player: &Player,
    item: &mut ItemStack,
    position: BlockPos,
    new_state: BlockStateId,
    pay: impl FnOnce(&mut ItemStack),
) -> Result<BlockStateId, BlockActionResult> {
    let world = player.world();
    if world.cancelled_by_plugin(|| {
        EntityChangeBlockEvent::to_state(world.clone(), player.entity_id(), position, new_state)
    }) {
        player.resend_inventory();
        return Err(BlockActionResult::Pass);
    }
    let unused = item.clone();
    pay(item);
    ask_block_place(player, position, new_state, position, player.clicked_hand()).ok_or_else(|| {
        *item = unused;
        BlockActionResult::Fail
    })
}

/// Asks `EntityPlaceEvent` about an entity that an item puts into the world after a click on
/// `clicked`. If a plugin objects, the client gets its real inventory back.
pub fn ask_entity_place(
    player: &Player,
    entity: &Arc<dyn EntityBase>,
    clicked: BlockPos,
    face: BlockDirection,
    hand: Hand,
) -> bool {
    let world = player.world();
    let refused = world.with_unplaced_entity(entity, || {
        world.cancelled_by_plugin(|| EntityPlaceEvent {
            entity_id: entity.get_entity().entity_id,
            player: world.get_player_by_uuid(player.gameprofile.id),
            block_pos: clicked,
            face,
            hand,
            cancelled: false,
        })
    });
    if refused {
        player.resend_inventory();
    }
    !refused
}
