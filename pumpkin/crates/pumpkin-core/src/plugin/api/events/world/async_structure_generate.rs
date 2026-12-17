use crate::world::World;
use pumpkin_macros::Event;
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// Why a structure is placed, Bukkit `AsyncStructureGenerateEvent.Cause` (same order).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructureGenerateCause {
    /// `/place structure`.
    Command,
    /// World generation.
    WorldGeneration,
    /// A plugin placed it.
    Custom,
}

/// Paper `AsyncStructureGenerateEvent`: a structure is about to be placed in a chunk.
///
/// Fired before the pieces are placed
/// (`StructureStart.placeInChunk` -> `CraftStructureTransformer`). Not cancellable. A plugin that
/// keeps block or entity transformers for this placement sets `transform_token` (and which kinds
/// it has); it then gets a [`super::StructureTransformEvent`] with what the pieces placed.
#[derive(Event, Clone)]
pub struct AsyncStructureGenerateEvent {
    /// The world the structure is placed in.
    pub world: Arc<World>,
    /// Paper's `!Bukkit.isPrimaryThread()`: true on generation threads.
    pub is_async: bool,
    pub cause: StructureGenerateCause,
    /// The structure's registry key, e.g. `minecraft:village_plains`.
    pub structure: String,
    /// The area pieces are placed in: the chunk's writable area for world generation.
    pub min: BlockPos,
    pub max: BlockPos,
    /// The chunk the pieces are placed in.
    pub chunk_x: i32,
    pub chunk_z: i32,
    /// Write-back: not 0 = the transformers of this token run over the placement.
    pub transform_token: u64,
    /// Write-back: there is a block transformer (Paper `canTransformBlocks`).
    pub transform_blocks: bool,
    /// Write-back: there is an entity transformer.
    pub transform_entities: bool,
}

impl AsyncStructureGenerateEvent {
    #[must_use]
    #[expect(clippy::too_many_arguments)]
    pub const fn new(
        world: Arc<World>,
        is_async: bool,
        cause: StructureGenerateCause,
        structure: String,
        min: BlockPos,
        max: BlockPos,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Self {
        Self {
            world,
            is_async,
            cause,
            structure,
            min,
            max,
            chunk_x,
            chunk_z,
            transform_token: 0,
            transform_blocks: false,
            transform_entities: false,
        }
    }
}
