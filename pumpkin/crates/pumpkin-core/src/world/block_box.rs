//! Block states of a small box read once per chunk (Lithium `world.chunk_access` spirit).
//!
//! Collision, inside-block and fluid scans of an entity read every block of a box around it.
//! Read one by one, each block takes the chunk map's shard lock and the chunk's section lock,
//! two contended atomic round trips each when many threads tick entities. [`BlockBox`] takes
//! both locks once per chunk column the box touches, copies the state ids out and drops the
//! locks again before any game logic runs, so no lock is held while a block reacts. It holds
//! no data after the scan: there is nothing to invalidate.
//!
//! The answers are the ones [`World::get_block_state_id`] gives at the time of the read: a
//! block outside the build limit or in an unloaded chunk is air, and a block a growth placed
//! on this thread is not visible here, so a scan during a growth capture reads block by block.

use pumpkin_data::{Block, BlockStateId};
use pumpkin_util::math::{position::BlockPos, vector2::Vector2};

use super::World;

/// Blocks per box at most; larger scans read block by block.
const MAX_BLOCKS: usize = 128;

/// The state ids of every block in a box, in [`BlockPos::iterate`] order.
pub struct BlockBox {
    min: BlockPos,
    size_x: usize,
    size_y: usize,
    ids: [BlockStateId; MAX_BLOCKS],
}

impl BlockBox {
    /// Reads the box `min..=max`, or `None` when the switch is off, the box is too large or
    /// lies at the edge of the world, or a growth is captured on this thread: then the caller
    /// reads block by block.
    pub fn read(world: &World, min: BlockPos, max: BlockPos) -> Option<Self> {
        if !pumpkin_util::lith::BLOCK_BOX_READS.on() {
            return None;
        }
        let (lo, hi) = (
            BlockPos::new(
                min.0.x.min(max.0.x),
                min.0.y.min(max.0.y),
                min.0.z.min(max.0.z),
            ),
            BlockPos::new(
                min.0.x.max(max.0.x),
                min.0.y.max(max.0.y),
                min.0.z.max(max.0.z),
            ),
        );
        let size_x = usize::try_from(i64::from(hi.0.x) - i64::from(lo.0.x) + 1).ok()?;
        let size_y = usize::try_from(i64::from(hi.0.y) - i64::from(lo.0.y) + 1).ok()?;
        let size_z = usize::try_from(i64::from(hi.0.z) - i64::from(lo.0.z) + 1).ok()?;
        if size_x
            .checked_mul(size_y)
            .and_then(|n| n.checked_mul(size_z))
            .is_none_or(|n| n > MAX_BLOCKS)
            || !World::is_valid_horizontally(lo)
            || !World::is_valid_horizontally(hi)
            || super::growth::is_capturing(world)
        {
            return None;
        }
        let mut ids = [Block::AIR.default_state.id; MAX_BLOCKS];
        let y0 = lo.0.y.max(world.get_bottom_y());
        let y1 = hi.0.y.min(world.get_top_y());
        if y0 <= y1 {
            for chunk_z in lo.0.z >> 4..=hi.0.z >> 4 {
                let z0 = lo.0.z.max(chunk_z << 4);
                let z1 = hi.0.z.min((chunk_z << 4) + 15);
                for chunk_x in lo.0.x >> 4..=hi.0.x >> 4 {
                    let x0 = lo.0.x.max(chunk_x << 4);
                    let x1 = hi.0.x.min((chunk_x << 4) + 15);
                    let Some(chunk) = world
                        .level
                        .loaded_chunks
                        .get(&Vector2::new(chunk_x, chunk_z))
                    else {
                        continue;
                    };
                    let (base_x, base_z) = (chunk_x << 4, chunk_z << 4);
                    chunk.section.visit_blocks_absolute_y(
                        ((x0 - base_x) as usize, (x1 - base_x) as usize),
                        (y0, y1),
                        ((z0 - base_z) as usize, (z1 - base_z) as usize),
                        |x, y, z, id| {
                            if let Some(id) = id {
                                let dx = (base_x + x as i32 - lo.0.x) as usize;
                                let dy = (y - lo.0.y) as usize;
                                let dz = (base_z + z as i32 - lo.0.z) as usize;
                                ids[(dz * size_y + dy) * size_x + dx] = id;
                            }
                        },
                    );
                }
            }
        }
        Some(Self {
            min: lo,
            size_x,
            size_y,
            ids,
        })
    }

    /// The state id at `pos`, which must lie in the box.
    #[inline]
    #[must_use]
    pub const fn get(&self, pos: &BlockPos) -> BlockStateId {
        let x = (pos.0.x - self.min.0.x) as usize;
        let y = (pos.0.y - self.min.0.y) as usize;
        let z = (pos.0.z - self.min.0.z) as usize;
        self.ids[(z * self.size_y + y) * self.size_x + x]
    }
}

/// Reads blocks from a [`BlockBox`] while there is one, else from the world.
pub struct BoxReader<'a> {
    world: &'a World,
    block_box: Option<BlockBox>,
}

impl<'a> BoxReader<'a> {
    /// A reader for the blocks `min..=max` of `world`.
    pub fn new(world: &'a World, min: BlockPos, max: BlockPos) -> Self {
        Self {
            world,
            block_box: BlockBox::read(world, min, max),
        }
    }

    /// The state id at `pos` (inside the box given to [`Self::new`]).
    #[inline]
    #[must_use]
    pub fn state_id(&self, pos: &BlockPos) -> BlockStateId {
        self.block_box.as_ref().map_or_else(
            || self.world.get_block_state_id(pos),
            |block_box| block_box.get(pos),
        )
    }

    /// From now on reads the world: a block may have changed since the box was read.
    pub const fn invalidate(&mut self) {
        self.block_box = None;
    }
}
