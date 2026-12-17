//! Paper's structure transformers (`CraftStructureTransformer`, `TransformerLevelAccessor`).
//!
//! The block and entity transformers a plugin set on `AsyncStructureGenerateEvent` run over
//! what the pieces of one start place in one chunk.
//!
//! Paper calls the transformers inside every `setBlock`/`addFreshEntity` of the pieces. Pumpkin
//! records the pieces' writes while they are placed and sends them in one batch per start and
//! chunk ([`crate::world::WorldPortalExt::structure_transform`]), then puts the transformed
//! states, block entities and entities in the chunk, in the order they were placed. The
//! transformer calls, their order, the original and world states they see and the results are
//! Paper's; what differs is that the pieces themselves read the untransformed blocks while they
//! are still being placed.

use std::sync::{Mutex, PoisonError};

use pumpkin_data::{BlockState, BlockStateId, structures::StructureKeys};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::random::RandomGenerator;
use rustc_hash::FxHashMap;

use crate::ProtoChunk;
use crate::generation::structure::structures::StructurePiecesCollector;
use crate::world::WorldPortalExt;

/// What a plugin asked for in `AsyncStructureGenerateEvent`: the transformers of `token` run over
/// this start's placement in the chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StructureTransformRequest {
    /// Chosen by the plugin that holds the transformers; never 0.
    pub token: u64,
    /// `canTransformBlocks()`: at least one block transformer.
    pub blocks: bool,
    /// At least one entity transformer.
    pub entities: bool,
}

/// One `setBlock` of a piece: the state it places and the block entity that goes with it.
#[derive(Clone, Debug, PartialEq)]
pub struct TransformBlock {
    pub pos: BlockPos,
    pub state: u16,
    /// The block entity as the piece saves it (with `id`, `x`, `y`, `z`).
    pub block_entity: Option<NbtCompound>,
}

/// One `addFreshEntity` of a piece.
#[derive(Clone, Debug, PartialEq)]
pub struct TransformEntity {
    pub nbt: NbtCompound,
    /// Paper's `allowedToSpawn`; false = the entity is not added.
    pub allowed: bool,
    /// How many of [`StructureTransformBatch::blocks`] the piece wrote before it added this
    /// entity: Paper's `TransformerLevelAccessor` runs the transformers inline, so this entity's
    /// transformers come after those blocks' and before the rest (TransformerLevelAccessor.java
    /// :37-98).
    pub blocks_before: u32,
}

/// The writes of one start in one chunk, sent to the transformers and written back by them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StructureTransformBatch {
    pub token: u64,
    pub structure: Option<StructureKeys>,
    pub chunk_x: i32,
    pub chunk_z: i32,
    /// The lowest y of `region`.
    pub min_y: i32,
    /// The chunk's block states before this start was placed, index
    /// `((y - min_y) * 16 + (z & 15)) * 16 + (x & 15)`: what `LimitedRegion` reads.
    pub region: Vec<u16>,
    /// The writes in the order the pieces made them. Without block transformers this is empty
    /// and the blocks are not touched.
    pub blocks: Vec<TransformBlock>,
    /// Without entity transformers this is empty and the entities are not touched.
    pub entities: Vec<TransformEntity>,
}

/// A `setBlock` while a start with transformers is placed.
pub(crate) struct RecordedWrite {
    pub(crate) pos: BlockPos,
    pub(crate) state: u16,
    /// False for a write Paper does not send through the transformers.
    pub(crate) transform: bool,
}

/// Records the writes of the start being placed, see [`ProtoChunk::set_block_state`].
pub(crate) struct StructureRecorder {
    pub(crate) blocks: bool,
    pub(crate) paused: bool,
    pub(crate) writes: Vec<RecordedWrite>,
    /// Block entities placed without the transformers, with the number of writes before them.
    untransformed_block_entities: Vec<(usize, NbtCompound)>,
    block_entity_start: usize,
    entity_start: usize,
    /// For every entity added (not paused): the transformed writes before it.
    entity_blocks_before: Vec<u32>,
}

/// A write of the recording in placement order.
enum Placed {
    /// The index of the write in [`StructureTransformBatch::blocks`].
    Transformed(usize),
    Untransformed(BlockPos, u16),
}

impl ProtoChunk {
    fn start_structure_recording(&mut self, request: StructureTransformRequest) {
        self.structure_recorder = Some(Box::new(StructureRecorder {
            blocks: request.blocks,
            paused: false,
            writes: Vec::new(),
            untransformed_block_entities: Vec::new(),
            block_entity_start: self.pending_block_entities.len(),
            entity_start: self.pending_structure_entities.len(),
            entity_blocks_before: Vec::new(),
        }));
    }

    /// Called by [`ProtoChunk::add_structure_entity`]: notes where in the writes the entity came.
    pub(crate) fn record_structure_entity(&mut self) {
        if let Some(recorder) = self.structure_recorder.as_deref_mut()
            && !recorder.paused
        {
            let before = recorder
                .writes
                .iter()
                .filter(|write| write.transform)
                .count();
            recorder
                .entity_blocks_before
                .push(u32::try_from(before).unwrap_or(u32::MAX));
        }
    }

    /// Runs `place` past the transformers: Paper places it on the level itself, e.g. in
    /// `Structure.afterPlace`.
    pub fn without_structure_transformers<R>(&mut self, place: impl FnOnce(&mut Self) -> R) -> R {
        let Some(recorder) = self.structure_recorder.as_deref_mut() else {
            return place(self);
        };
        let was = std::mem::replace(&mut recorder.paused, true);
        let records_blocks = recorder.blocks;
        let block_entities = if records_blocks {
            self.pending_block_entities.len()
        } else {
            usize::MAX
        };
        let entities = self.pending_structure_entities.len();
        let result = place(self);
        if let Some(recorder) = self.structure_recorder.as_deref_mut() {
            recorder.paused = was;
            let writes = recorder.writes.len();
            let from = block_entities.min(self.pending_block_entities.len());
            recorder.untransformed_block_entities.extend(
                self.pending_block_entities
                    .drain(from..)
                    .map(|nbt| (writes, nbt)),
            );
            // Entities Paper adds to the level itself stay out of the batch: they move before the
            // recorded ones.
            let added = self.pending_structure_entities.len() - entities;
            self.pending_structure_entities[recorder.entity_start..].rotate_right(added);
            recorder.entity_start += added;
        }
        result
    }

    /// The chunk's states in the batch's `((y - min_y) * 16 + z) * 16 + x` order (not
    /// `flat_block_map`'s section/x/y/z order).
    fn region_snapshot(&self) -> Vec<u16> {
        let height = i32::from(self.height());
        let mut region = Vec::with_capacity(256 * height as usize);
        for y in 0..height {
            for z in 0..16 {
                for x in 0..16 {
                    region.push(self.get_block_state_raw(x, y, z).as_u16());
                }
            }
        }
        region
    }

    /// Ends the recording: the batch of what was recorded, taken out of the chunk, and the
    /// order of all writes.
    fn finish_structure_recording(
        &mut self,
        request: StructureTransformRequest,
        structure: StructureKeys,
    ) -> (
        StructureTransformBatch,
        Vec<Placed>,
        Vec<(usize, NbtCompound)>,
    ) {
        let Some(recorder) = self.structure_recorder.take() else {
            return (StructureTransformBatch::default(), Vec::new(), Vec::new());
        };
        let mut batch = StructureTransformBatch {
            token: request.token,
            structure: Some(structure),
            chunk_x: self.x,
            chunk_z: self.z,
            min_y: i32::from(self.bottom_y()),
            ..StructureTransformBatch::default()
        };
        let mut order = Vec::with_capacity(recorder.writes.len());
        if request.blocks {
            let mut last_write: FxHashMap<BlockPos, usize> = FxHashMap::default();
            for write in recorder.writes {
                if write.transform {
                    last_write.insert(write.pos, batch.blocks.len());
                    order.push(Placed::Transformed(batch.blocks.len()));
                    batch.blocks.push(TransformBlock {
                        pos: write.pos,
                        state: write.state,
                        block_entity: None,
                    });
                } else {
                    order.push(Placed::Untransformed(write.pos, write.state));
                }
            }
            // A piece places the block and then its block entity: both are the one state Paper
            // hands to the transformers (`CraftBlockEntityState`).
            let start = recorder
                .block_entity_start
                .min(self.pending_block_entities.len());
            let block_entities: Vec<NbtCompound> =
                self.pending_block_entities.drain(start..).collect();
            for nbt in block_entities {
                let pos = block_entity_pos(&nbt);
                if let Some(&index) = last_write.get(&pos) {
                    batch.blocks[index].block_entity = Some(nbt);
                } else {
                    last_write.insert(pos, batch.blocks.len());
                    order.push(Placed::Transformed(batch.blocks.len()));
                    batch.blocks.push(TransformBlock {
                        pos,
                        state: self.get_block_state(&pos.0).as_u16(),
                        block_entity: Some(nbt),
                    });
                }
            }
        }
        if request.entities {
            let start = recorder
                .entity_start
                .min(self.pending_structure_entities.len());
            let mut blocks_before = recorder.entity_blocks_before.iter().copied();
            let all_blocks = u32::try_from(batch.blocks.len()).unwrap_or(u32::MAX);
            batch.entities = self
                .pending_structure_entities
                .drain(start..)
                .map(|nbt| TransformEntity {
                    nbt,
                    allowed: true,
                    blocks_before: blocks_before.next().unwrap_or(all_blocks),
                })
                .collect();
        }
        (batch, order, recorder.untransformed_block_entities)
    }

    /// Puts the transformers' answer in the chunk, in placement order.
    fn apply_structure_transform(
        &mut self,
        request: StructureTransformRequest,
        batch: StructureTransformBatch,
        order: Vec<Placed>,
        untransformed_block_entities: Vec<(usize, NbtCompound)>,
    ) {
        if request.blocks {
            let mut blocks: Vec<Option<TransformBlock>> =
                batch.blocks.into_iter().map(Some).collect();
            let mut final_block_entity: FxHashMap<BlockPos, Option<NbtCompound>> =
                FxHashMap::default();
            let mut untransformed = untransformed_block_entities.into_iter().peekable();
            for (index, placed) in order.into_iter().enumerate() {
                while let Some((_, nbt)) = untransformed.next_if(|(at, _)| *at <= index) {
                    final_block_entity.insert(block_entity_pos(&nbt), Some(nbt));
                }
                let (pos, state, block_entity) = match placed {
                    Placed::Transformed(at) => {
                        let Some(block) = blocks.get_mut(at).and_then(Option::take) else {
                            continue;
                        };
                        let block_entity = block.block_entity.map(|mut nbt| {
                            nbt.put_int("x", block.pos.0.x);
                            nbt.put_int("y", block.pos.0.y);
                            nbt.put_int("z", block.pos.0.z);
                            nbt
                        });
                        (block.pos, block.state, block_entity)
                    }
                    Placed::Untransformed(pos, state) => (pos, state, None),
                };
                let state = BlockState::from_id(BlockStateId::new_or_air(state));
                self.set_block_state(pos.0.x, pos.0.y, pos.0.z, state);
                final_block_entity.insert(pos, block_entity);
            }
            for (_, nbt) in untransformed {
                final_block_entity.insert(block_entity_pos(&nbt), Some(nbt));
            }
            // The last write of a position decides its block entity; one without a block entity
            // (e.g. a chest turned into stone) removes the one placed before.
            self.pending_block_entities
                .retain(|nbt| !final_block_entity.contains_key(&block_entity_pos(nbt)));
            let mut kept: Vec<_> = final_block_entity.into_values().flatten().collect();
            kept.sort_by_key(|nbt| {
                let pos = block_entity_pos(nbt);
                (pos.0.y, pos.0.z, pos.0.x)
            });
            self.pending_block_entities.extend(kept);
        }
        if request.entities {
            for entity in batch.entities {
                if entity.allowed {
                    let mut nbt = entity.nbt;
                    // Not read from disk: Pumpkin finishes the spawn like for any structure mob.
                    nbt.child_tags.remove("UUID");
                    self.pending_structure_entities.push(nbt);
                }
            }
        }
    }
}

fn block_entity_pos(nbt: &NbtCompound) -> BlockPos {
    BlockPos::new(
        nbt.get_int("x").unwrap_or_default(),
        nbt.get_int("y").unwrap_or_default(),
        nbt.get_int("z").unwrap_or_default(),
    )
}

/// Paper `StructureStart.placeInChunk` with the `CraftStructureTransformer` of the generate event.
///
/// Places the pieces of `collector` that reach the chunk and runs the transformers of `request`
/// over what they placed.
pub fn place_start_in_chunk(
    collector: &Mutex<StructurePiecesCollector>,
    chunk: &mut ProtoChunk,
    portal: &dyn WorldPortalExt,
    random: &mut RandomGenerator,
    seed: i64,
    structure: StructureKeys,
    request: Option<StructureTransformRequest>,
) {
    // The collector lock is held only while placing: the transformers run without it, other
    // chunks may be placing the same start.
    let mut place = |chunk: &mut ProtoChunk| {
        collector
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .generate_in_chunk(chunk, portal, random, seed);
    };
    match request.filter(|request| request.blocks || request.entities) {
        Some(request) => place_with_transformers(chunk, structure, request, place, |batch| {
            portal.structure_transform(batch);
        }),
        None => place(chunk),
    }
    // `this.structure.afterPlace(level, ...)` after `transformerAccessor.getStructureTransformer()
    // .discard()`: on the transformed chunk, past the transformers.
    collector
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .after_place_in_chunk(chunk, portal, random, seed);
}

/// Runs `place` with the transformers of `request`: what it places goes through `transform`
/// (normally [`WorldPortalExt::structure_transform`]) before it is put in `chunk`.
pub fn place_with_transformers(
    chunk: &mut ProtoChunk,
    structure: StructureKeys,
    request: StructureTransformRequest,
    place: impl FnOnce(&mut ProtoChunk),
    transform: impl FnOnce(&mut StructureTransformBatch),
) {
    let region = chunk.region_snapshot();
    chunk.start_structure_recording(request);
    place(chunk);
    let (mut batch, order, untransformed) = chunk.finish_structure_recording(request, structure);
    batch.region = region;
    transform(&mut batch);
    chunk.apply_structure_transform(request, batch, order, untransformed);
}
