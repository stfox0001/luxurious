use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// Paper `AsyncStructureSpawnEvent`: a structure start was created.
///
/// Fired while the start chunk is generated
/// (`ChunkGenerator.tryGenerateStructure`). Fired on a generation thread. Cancel = the structure
/// is not placed (and no other structure of its structure set is tried in that chunk).
#[cancellable]
#[derive(Event, Clone)]
pub struct AsyncStructureSpawnEvent {
    /// The world that is generated.
    pub world: Arc<World>,
    /// The structure's registry key, e.g. `minecraft:village_plains`.
    pub structure: String,
    /// The start's bounding box (`StructureStart.getBoundingBox()`), inclusive corners.
    pub min: BlockPos,
    pub max: BlockPos,
    /// The chunk the start belongs to.
    pub chunk_x: i32,
    pub chunk_z: i32,
}

impl AsyncStructureSpawnEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        structure: String,
        min: BlockPos,
        max: BlockPos,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Self {
        Self {
            world,
            structure,
            min,
            max,
            chunk_x,
            chunk_z,
            cancelled: false,
        }
    }
}
