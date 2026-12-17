//! Blocks that change by themselves, with the plugin events that go before it.

use std::sync::Arc;

use pumpkin_data::BlockStateId;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

use super::World;
use crate::plugin::api::events::block::{
    block_fade::BlockFadeEvent, block_form::BlockFormEvent, block_grow::BlockGrowEvent,
    block_spread::BlockSpreadEvent,
};

impl World {
    /// Lets the block at `source` spread to `target` as `new_state`, or as the state a plugin
    /// chose. Returns `false` if a plugin objects.
    pub fn spread_block(
        self: &Arc<Self>,
        source: &BlockPos,
        target: &BlockPos,
        new_state: BlockStateId,
        flags: BlockFlags,
    ) -> bool {
        let new_state = match self
            .plugin_event(|| BlockSpreadEvent::new(*source, *target, self.clone(), new_state))
        {
            Some(event) if event.cancelled => return false,
            Some(event) => event.new_state_id,
            None => new_state,
        };
        self.set_block_state(target, new_state, flags);
        true
    }

    /// Lets `new_state` grow at `position`, or the state a plugin chose. Returns `false` if a
    /// plugin objects.
    pub fn grow_block(
        self: &Arc<Self>,
        position: &BlockPos,
        new_state: BlockStateId,
        flags: BlockFlags,
    ) -> bool {
        let new_state = match self.plugin_event(|| {
            let (old_block, old_state) = self.get_block_and_state_id(position);
            BlockGrowEvent::new(
                self.clone(),
                old_block,
                old_state,
                new_state.to_block(),
                new_state,
                *position,
            )
        }) {
            Some(event) if event.cancelled => return false,
            Some(event) => event.new_state_id,
            None => new_state,
        };
        self.set_block_state(position, new_state, flags);
        true
    }

    /// Lets `new_state` form at `position`, or the state a plugin chose. Returns `false` if a
    /// plugin objects.
    pub fn form_block(
        self: &Arc<Self>,
        position: &BlockPos,
        new_state: BlockStateId,
        flags: BlockFlags,
    ) -> bool {
        let Some(new_state) = self.ask_block_form(position, new_state) else {
            return false;
        };
        self.set_block_state(position, new_state, flags);
        true
    }

    /// The state that forms at `position`: `new_state`, or the one a plugin chose. `None` if a
    /// plugin objects.
    pub fn ask_block_form(
        self: &Arc<Self>,
        position: &BlockPos,
        new_state: BlockStateId,
    ) -> Option<BlockStateId> {
        match self.plugin_event(|| BlockFormEvent::of_state(self.clone(), *position, new_state)) {
            Some(event) if event.cancelled => None,
            Some(event) => Some(event.new_state_id),
            None => Some(new_state),
        }
    }

    /// Whether the block at `position` may fade to `new_state`. Plugins cannot choose another
    /// state here, as in Paper.
    pub fn may_fade(self: &Arc<Self>, position: &BlockPos, new_state: BlockStateId) -> bool {
        !self.cancelled_by_plugin(|| {
            BlockFadeEvent::new(self.clone(), *position, self.get_block(position), new_state)
        })
    }
}
