//! Paper's `captureTreeGeneration`: what grows is collected first and placed once the plugins have
//! seen it.

use std::{
    cell::{Cell, RefCell},
    sync::Arc,
};

use pumpkin_data::BlockStateId;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;
use rustc_hash::FxHashMap;

use super::World;
use crate::{
    block::entities::BlockEntity,
    entity::player::Player,
    plugin::api::events::{
        block::block_fertilize::BlockFertilizeEvent,
        world::structure_grow::{StructureGrowEvent, TreeType},
    },
};

thread_local! {
    /// Whether `CAPTURE` is set. Every block read looks at this.
    static CAPTURING: Cell<bool> = const { Cell::new(false) };
    static CAPTURE: RefCell<Option<Capture>> = const { RefCell::new(None) };
}

struct Capture {
    world: Arc<World>,
    /// In the order they were first set.
    blocks: Vec<(BlockPos, BlockStateId, BlockFlags)>,
    index: FxHashMap<BlockPos, usize>,
    block_entities: Vec<Arc<dyn BlockEntity>>,
    tree_type: Option<TreeType>,
}

impl Capture {
    fn new(world: Arc<World>) -> Self {
        Self {
            world,
            blocks: Vec::new(),
            index: FxHashMap::default(),
            block_entities: Vec::new(),
            tree_type: None,
        }
    }

    fn state_id(&self, pos: &BlockPos) -> Option<BlockStateId> {
        self.index.get(pos).map(|&index| self.blocks[index].1)
    }

    fn set(&mut self, pos: BlockPos, state_id: BlockStateId, flags: BlockFlags) {
        if let Some(&index) = self.index.get(&pos) {
            self.blocks[index] = (pos, state_id, flags);
        } else {
            self.index.insert(pos, self.blocks.len());
            self.blocks.push((pos, state_id, flags));
        }
    }
}

/// Ends the capture even if the growth panics.
pub(crate) struct CaptureGuard;

/// Starts a growth capture on this thread for `world` until the guard drops.
#[cfg(test)]
pub(crate) fn capture_for_test(world: &Arc<World>) -> CaptureGuard {
    CaptureGuard::start(world)
}

impl CaptureGuard {
    fn start(world: &Arc<World>) -> Self {
        CAPTURE.set(Some(Capture::new(world.clone())));
        CAPTURING.set(true);
        Self
    }
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        CAPTURING.set(false);
        CAPTURE.take();
    }
}

#[inline]
fn with_capture<R>(world: &World, f: impl FnOnce(&mut Capture) -> R) -> Option<R> {
    if !CAPTURING.get() {
        return None;
    }
    CAPTURE.with_borrow_mut(|capture| {
        capture
            .as_mut()
            .filter(|capture| std::ptr::eq(Arc::as_ptr(&capture.world), world))
            .map(f)
    })
}

/// The state a growth on this thread gave the block.
#[inline]
pub(super) fn captured_state(world: &World, pos: &BlockPos) -> Option<BlockStateId> {
    with_capture(world, |capture| capture.state_id(pos)).flatten()
}

/// Whether blocks set on this thread belong to a growth, see [`capture_block`].
#[inline]
pub(super) fn is_capturing(world: &World) -> bool {
    with_capture(world, |_| ()).is_some()
}

pub(super) fn capture_block(
    world: &World,
    pos: &BlockPos,
    state_id: BlockStateId,
    flags: BlockFlags,
) {
    with_capture(world, |capture| capture.set(*pos, state_id, flags));
}

pub(super) fn capture_block_entity(world: &World, block_entity: &Arc<dyn BlockEntity>) -> bool {
    with_capture(world, |capture| {
        capture.block_entities.push(block_entity.clone());
    })
    .is_some()
}

/// Tells the plugins that the blocks captured right now are a tree.
pub fn set_tree_type(world: &World, tree_type: TreeType) {
    with_capture(world, |capture| capture.tree_type = Some(tree_type));
}

pub enum GrowthCause {
    Natural,
    Dispenser,
    BoneMeal(Option<Arc<Player>>),
}

impl World {
    /// Runs `grow`, but places the blocks it sets only if no plugin minds. Returns the result of
    /// `grow` and whether its blocks were placed.
    pub fn grow_with_plugins<R>(
        self: &Arc<Self>,
        pos: BlockPos,
        cause: &GrowthCause,
        grow: impl FnOnce() -> R,
    ) -> (R, bool) {
        let listened = self.server.upgrade().is_some_and(|server| {
            let plugins = &server.plugin_manager;
            plugins.has_handlers::<StructureGrowEvent>()
                || (!matches!(cause, GrowthCause::Natural)
                    && plugins.has_handlers::<BlockFertilizeEvent>())
        });
        // A sapling that grows because of bone meal is part of what the bone meal does.
        if !listened || CAPTURING.get() {
            return (grow(), true);
        }
        let guard = CaptureGuard::start(self);
        let result = grow();
        let capture = CAPTURE.take();
        drop(guard);
        let placed = capture.is_none_or(|capture| capture.place(pos, cause));
        (result, placed)
    }
}

impl Capture {
    fn place(self, pos: BlockPos, cause: &GrowthCause) -> bool {
        if self.blocks.is_empty() {
            return true;
        }
        let world = &self.world;
        let (bone_meal, player) = match cause {
            GrowthCause::Natural | GrowthCause::Dispenser => (false, None),
            GrowthCause::BoneMeal(player) => (true, player.clone()),
        };
        let mut cancelled = false;
        let mut blocks: Vec<_> = self
            .blocks
            .iter()
            .map(|(pos, state_id, _)| (*pos, *state_id))
            .collect();
        if let Some(tree_type) = self.tree_type
            && let Some(event) = world.plugin_event(|| {
                StructureGrowEvent::new(
                    world.clone(),
                    pos,
                    tree_type,
                    bone_meal,
                    player.clone(),
                    blocks.clone(),
                )
            })
        {
            cancelled = event.cancelled;
            blocks = event.blocks;
        }
        if !matches!(cause, GrowthCause::Natural)
            && let Some(event) = world.plugin_event(|| {
                let mut event =
                    BlockFertilizeEvent::new(pos, world.clone(), player.clone(), blocks.clone());
                event.cancelled = cancelled;
                event
            })
        {
            cancelled = event.cancelled;
            blocks = event.changed_blocks;
        }
        if cancelled {
            return false;
        }
        for (pos, state_id) in &blocks {
            let flags = self
                .index
                .get(pos)
                .map_or(BlockFlags::NOTIFY_ALL, |&index| self.blocks[index].2);
            world.set_block_state(pos, *state_id, flags);
        }
        for block_entity in &self.block_entities {
            let pos = block_entity.get_position();
            if self.state_id(&pos) == Some(world.get_block_state_id(&pos)) {
                world.add_block_entity(block_entity.clone());
            }
        }
        true
    }
}
