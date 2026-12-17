use std::sync::Arc;

use pumpkin_data::BlockDirection;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::{Hand, math::position::BlockPos};

use crate::{
    entity::EntityBase,
    plugin::api::events::player::player_interact_event::{InteractAction, PlayerInteractEvent},
    world::World,
};

/// An event that occurs when an entity interacts with a block.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityInteractEvent {
    /// The ID of the entity.
    pub entity_id: i32,
    /// Position of the interacted block.
    pub block_pos: BlockPos,
}

impl EntityInteractEvent {
    #[must_use]
    pub const fn new(entity_id: i32, block_pos: BlockPos) -> Self {
        Self {
            entity_id,
            block_pos,
            cancelled: false,
        }
    }
}

/// Whether a plugin forbids `entity` to set off the block at `pos` by touching it.
///
/// Like Paper, players are asked about with [`PlayerInteractEvent`] and everything else with
/// [`EntityInteractEvent`].
pub fn touch_cancelled(world: &Arc<World>, entity: &dyn EntityBase, pos: &BlockPos) -> bool {
    let entity_id = entity.get_entity().entity_id;
    if entity.get_player().is_none() {
        return world.cancelled_by_plugin(|| EntityInteractEvent::new(entity_id, *pos));
    }
    let Some(player) = world.get_player_by_id(entity_id) else {
        return false;
    };
    world.cancelled_by_plugin(|| {
        PlayerInteractEvent::new(
            &player,
            InteractAction::Physical,
            world.get_block(pos),
            Some(*pos),
            BlockDirection::Up,
            Hand::Right,
        )
    })
}
