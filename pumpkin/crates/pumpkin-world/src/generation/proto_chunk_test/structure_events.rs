//! Paper's structure events through the generation hooks of `WorldPortalExt`:
//! `AsyncStructureSpawnEvent` (`ChunkGenerator.tryGenerateStructure`) and
//! `AsyncStructureGenerateEvent` (`StructureStart.placeInChunk`).

use std::collections::HashMap;
use std::sync::Mutex;

use pumpkin_data::dimension::Dimension;
use pumpkin_data::structures::StructureKeys;
use pumpkin_util::math::block_box::BlockBox;
use pumpkin_util::world_seed::Seed;

use super::stage_parity::{TestBlockRegistry, TestGridCache};
use super::surface_biomes;
use crate::generation::generator::{VanillaGenerator, WorldGenerator};
use crate::generation::structure::structures::StructureInstance;
use crate::generation::structure::transform::{
    StructureTransformBatch, StructureTransformRequest, TransformBlock, TransformEntity,
    place_with_transformers,
};
use crate::generation::{get_world_gen, proto_chunk::ProtoChunk};
use crate::world::WorldPortalExt;
use pumpkin_data::{Block, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;

/// The shipwreck start of seed 0 in the overworld, from the vanilla dump
/// `assets/tests/structure_starts.json`: start chunk and `StructureStart.getBoundingBox()`.
const START: (i32, i32) = (-95, -64);
const START_BOX: [i32; 6] = [-1528, 90, -1013, -1501, 98, -1005];
/// A chunk that references that start (same dump).
const REFERRER: (i32, i32) = (-96, -64);

type Fired = (StructureKeys, [i32; 6], i32, i32);

/// A plugin's transformer: rewrites a batch.
type Transformer = fn(&mut StructureTransformBatch);

#[derive(Default)]
struct Recorder {
    cancel: Option<StructureKeys>,
    spawns: Mutex<Vec<Fired>>,
    generates: Mutex<Vec<Fired>>,
    /// The structure whose generate event gets transformers, and the transformer.
    transform: Option<(StructureKeys, Transformer)>,
    batches: Mutex<Vec<StructureTransformBatch>>,
}

const fn corners(b: &BlockBox) -> [i32; 6] {
    [b.min.x, b.min.y, b.min.z, b.max.x, b.max.y, b.max.z]
}

impl Recorder {
    fn cancelling(key: StructureKeys) -> Self {
        Self {
            cancel: Some(key),
            ..Self::default()
        }
    }

    fn spawns_of(&self, chunk: (i32, i32)) -> Vec<Fired> {
        self.spawns
            .lock()
            .unwrap()
            .iter()
            .filter(|fired| (fired.2, fired.3) == chunk)
            .copied()
            .collect()
    }
}

impl WorldPortalExt for Recorder {
    fn can_place_at(
        &self,
        block: &pumpkin_data::Block,
        state: &pumpkin_data::BlockState,
        block_accessor: &dyn crate::world::BlockAccessor,
        block_pos: &pumpkin_util::math::position::BlockPos,
    ) -> bool {
        TestBlockRegistry.can_place_at(block, state, block_accessor, block_pos)
    }

    fn mirror(
        &self,
        block: &pumpkin_data::Block,
        state_id: pumpkin_data::BlockStateId,
        mirror: pumpkin_data::Mirror,
    ) -> &'static pumpkin_data::BlockState {
        TestBlockRegistry.mirror(block, state_id, mirror)
    }

    fn rotate(
        &self,
        block: &pumpkin_data::Block,
        state_id: pumpkin_data::BlockStateId,
        rotation: pumpkin_data::Rotation,
    ) -> &'static pumpkin_data::BlockState {
        TestBlockRegistry.rotate(block, state_id, rotation)
    }

    fn spawn_mobs_for_chunk_generation(
        &self,
        _cache: &mut dyn crate::generation::proto_chunk::GenerationCache,
        _biome: &'static pumpkin_data::biome::Biome,
        _chunk_x: i32,
        _chunk_z: i32,
    ) {
    }

    fn structure_spawn(
        &self,
        structure: StructureKeys,
        bounding_box: &BlockBox,
        chunk_x: i32,
        chunk_z: i32,
    ) -> bool {
        self.spawns
            .lock()
            .unwrap()
            .push((structure, corners(bounding_box), chunk_x, chunk_z));
        self.cancel != Some(structure)
    }

    fn structure_generate(
        &self,
        structure: StructureKeys,
        chunk_box: &BlockBox,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Option<StructureTransformRequest> {
        self.generates
            .lock()
            .unwrap()
            .push((structure, corners(chunk_box), chunk_x, chunk_z));
        self.transform
            .filter(|(key, _)| *key == structure)
            .map(|_| StructureTransformRequest {
                token: 7,
                blocks: true,
                entities: true,
            })
    }

    fn structure_transform(&self, batch: &mut StructureTransformBatch) {
        let (_, transformer) = self.transform.expect("no transform was asked for");
        transformer(batch);
        self.batches.lock().unwrap().push(batch.clone());
    }
}

fn overworld() -> WorldGenerator {
    *get_world_gen(
        Seed(0),
        Dimension::OVERWORLD,
        false,
        Vec::new(),
        String::new(),
    )
}

fn noise(world_gen: &WorldGenerator) -> &VanillaGenerator {
    let WorldGenerator::Noise(generator) = world_gen else {
        unreachable!()
    };
    generator
}

fn with_starts(
    world_gen: &WorldGenerator,
    chunk: (i32, i32),
    events: &dyn WorldPortalExt,
) -> ProtoChunk {
    let mut proto = ProtoChunk::new(chunk.0, chunk.1, world_gen);
    proto.step_to_biomes(noise(world_gen));
    proto.set_structure_starts_with_events(noise(world_gen), events);
    proto
}

fn references_start(proto: &ProtoChunk) -> bool {
    proto
        .structure_references
        .iter()
        .any(|(key, _)| *key == StructureKeys::Shipwreck)
}

#[test]
fn the_spawn_event_has_the_start_chunk_and_vanillas_bounding_box() {
    let world_gen = overworld();
    let events = Recorder::default();
    let start = with_starts(&world_gen, START, &events);

    assert_eq!(
        events.spawns_of(START),
        vec![(StructureKeys::Shipwreck, START_BOX, START.0, START.1)]
    );
    assert!(matches!(
        start.structure_starts.get(&StructureKeys::Shipwreck),
        Some(StructureInstance::Start(_))
    ));

    // The referencing chunk gets the start, and the event is not fired a second time.
    let mut referrer = with_starts(&world_gen, REFERRER, &events);
    referrer.set_structure_references_with_events(noise(&world_gen), &events);
    assert!(references_start(&referrer));
    assert_eq!(events.spawns_of(START).len(), 1);
}

#[test]
fn a_cancelled_start_is_not_placed_and_no_other_structure_of_its_set_is_tried() {
    let world_gen = overworld();
    let events = Recorder::cancelling(StructureKeys::Shipwreck);
    let start = with_starts(&world_gen, START, &events);

    // Paper tryGenerateStructure returns true on cancel: shipwreck_beached (same set) is not
    // tried either, and the start is not stored.
    assert_eq!(
        events.spawns_of(START),
        vec![(StructureKeys::Shipwreck, START_BOX, START.0, START.1)]
    );
    assert!(
        !start
            .structure_starts
            .contains_key(&StructureKeys::Shipwreck)
    );
    assert!(
        !start
            .structure_starts
            .contains_key(&StructureKeys::ShipwreckBeached)
    );

    // No chunk references a cancelled start, also the ones that ask without events.
    let mut referrer = with_starts(&world_gen, REFERRER, &events);
    referrer.set_structure_references_with_events(noise(&world_gen), &events);
    assert!(!references_start(&referrer));
    let mut quiet = ProtoChunk::new(REFERRER.0, REFERRER.1, &world_gen);
    quiet.step_to_biomes(noise(&world_gen));
    quiet.set_structure_starts(noise(&world_gen));
    quiet.set_structure_references(noise(&world_gen));
    assert!(!references_start(&quiet));
    assert_eq!(events.spawns_of(START).len(), 1);
}

#[test]
fn a_reference_asks_once_for_a_start_whose_chunk_was_generated_before() {
    // After a restart the start chunk is on disk: its start was never asked in this run. The
    // first referencing chunk asks (Pumpkin keeps no starts on disk), every other one reuses it.
    let world_gen = overworld();
    let events = Recorder::cancelling(StructureKeys::Shipwreck);
    let mut referrer = with_starts(&world_gen, REFERRER, &events);
    referrer.set_structure_references_with_events(noise(&world_gen), &events);
    assert!(!references_start(&referrer));
    assert_eq!(
        events.spawns_of(START),
        vec![(StructureKeys::Shipwreck, START_BOX, START.0, START.1)]
    );
    let mut again = with_starts(&world_gen, REFERRER, &events);
    again.set_structure_references_with_events(noise(&world_gen), &events);
    assert_eq!(events.spawns_of(START).len(), 1);
}

/// Runs the start chunk to features with every chunk 8 around at references, like the scheduler.
fn generate_start_chunk(events: &Recorder) -> ProtoChunk {
    let world_gen = overworld();
    let generator = noise(&world_gen);
    let (cx, cz) = START;
    let mut chunks = HashMap::new();
    for nx in cx - 8..=cx + 8 {
        for nz in cz - 8..=cz + 8 {
            chunks.insert((nx, nz), with_starts(&world_gen, (nx, nz), events));
        }
    }
    for nx in cx - 1..=cx + 1 {
        for nz in cz - 1..=cz + 1 {
            let chunk = chunks.get_mut(&(nx, nz)).unwrap();
            chunk.set_structure_references_with_events(generator, events);
            chunk.step_to_noise(generator);
            chunk.step_to_surface(generator, &surface_biomes(&world_gen, nx, nz));
            chunk.step_to_carvers(generator);
        }
    }
    let mut grid = TestGridCache {
        center_pos: START,
        chunks,
    };
    ProtoChunk::generate_features_and_structure(&mut grid, events, &generator.random_config);
    grid.chunks.remove(&START).unwrap()
}

#[test]
fn the_generate_event_has_the_chunks_writable_area_for_every_start_with_a_piece_in_it() {
    let events = Recorder::default();
    generate_start_chunk(&events);
    // Paper getWritableArea: the chunk's columns, from one above the bottom (-64) to the top.
    let chunk_box = [-1520, -63, -1024, -1505, 319, -1009];
    let generates = events.generates.lock().unwrap().clone();
    assert!(
        generates.contains(&(StructureKeys::Shipwreck, chunk_box, START.0, START.1)),
        "{generates:?}"
    );
    assert!(
        generates
            .iter()
            .all(|fired| fired.1 == chunk_box && (fired.2, fired.3) == START),
        "{generates:?}"
    );
}

#[test]
fn a_cancelled_start_fires_no_generate_event() {
    let events = Recorder::cancelling(StructureKeys::Shipwreck);
    generate_start_chunk(&events);
    let generates = events.generates.lock().unwrap().clone();
    assert!(
        generates
            .iter()
            .all(|fired| fired.0 != StructureKeys::Shipwreck),
        "{generates:?}"
    );
}

/// Paper `CraftStructureTransformer`: a block transformer that turns every placed block into gold
/// and returns plain states (no block entity).
fn gild(batch: &mut StructureTransformBatch) {
    for block in &mut batch.blocks {
        if block.state != BlockStateId::AIR.as_u16() {
            block.state = Block::GOLD_BLOCK.default_state.id.as_u16();
        }
        block.block_entity = None;
    }
}

#[test]
fn a_block_transformer_replaces_what_the_shipwreck_places_in_the_chunk() {
    let events = Recorder {
        transform: Some((StructureKeys::Shipwreck, gild)),
        ..Recorder::default()
    };
    let chunk = generate_start_chunk(&events);
    let batches = events.batches.lock().unwrap().clone();
    assert_eq!(batches.len(), 1, "one start, one chunk");
    let batch = &batches[0];
    assert_eq!(
        (batch.token, batch.structure, batch.chunk_x, batch.chunk_z),
        (7, Some(StructureKeys::Shipwreck), START.0, START.1)
    );
    // LimitedRegion reads the chunk as it was before the start was placed.
    assert_eq!((batch.min_y, batch.region.len()), (-64, 384 * 256));
    assert!(!batch.blocks.is_empty());
    assert!(
        batch
            .blocks
            .iter()
            .all(|block| block.pos.0.x >> 4 == START.0 && block.pos.0.z >> 4 == START.1)
    );
    // The last write of every position decides it.
    let mut last = std::collections::HashMap::new();
    for block in &batch.blocks {
        last.insert(block.pos, block.state);
    }
    let gold = Block::GOLD_BLOCK.default_state.id;
    let mut gilded = 0;
    for (pos, state) in &last {
        let placed = chunk.get_block_state(&pos.0);
        assert_eq!(placed.as_u16(), *state, "{pos:?}");
        gilded += usize::from(placed == gold);
    }
    assert!(gilded > 100, "{gilded}");
    // The transformer dropped the chest block entities.
    assert!(
        chunk
            .pending_block_entities
            .iter()
            .all(|nbt| !last.contains_key(&BlockPos::new(
                nbt.get_int("x").unwrap(),
                nbt.get_int("y").unwrap(),
                nbt.get_int("z").unwrap()
            ))),
        "{:?}",
        chunk.pending_block_entities
    );
}

#[test]
fn without_transformers_the_shipwreck_is_placed_as_before() {
    let plain = generate_start_chunk(&Recorder::default());
    // A transformer that keeps everything changes nothing, block entities included.
    let kept = generate_start_chunk(&Recorder {
        transform: Some((StructureKeys::Shipwreck, |_| {})),
        ..Recorder::default()
    });
    assert_eq!(plain.flat_block_map, kept.flat_block_map);
    let mut a = plain.pending_block_entities;
    let mut b = kept.pending_block_entities;
    let key = |nbt: &NbtCompound| {
        (
            nbt.get_int("y").unwrap(),
            nbt.get_int("z").unwrap(),
            nbt.get_int("x").unwrap(),
        )
    };
    a.sort_by_key(key);
    b.sort_by_key(key);
    assert_eq!(a, b);
}

fn entity(id: &str, x: f64) -> NbtCompound {
    let mut nbt = NbtCompound::new();
    nbt.put_string("id", id.to_string());
    nbt.put_list(
        "Pos",
        vec![
            pumpkin_nbt::tag::NbtTag::Double(x),
            pumpkin_nbt::tag::NbtTag::Double(70.0),
            pumpkin_nbt::tag::NbtTag::Double(1.5),
        ],
    );
    nbt
}

fn chest(x: i32) -> NbtCompound {
    let mut nbt = NbtCompound::new();
    nbt.put_string("id", "minecraft:chest".to_string());
    nbt.put_int("x", x);
    nbt.put_int("y", 70);
    nbt.put_int("z", 1);
    nbt.put_string("LootTable", "minecraft:chests/igloo_chest".to_string());
    nbt
}

#[test]
#[expect(clippy::too_many_lines)]
fn transformers_see_every_write_in_order_and_remove_an_entity() {
    let world_gen = overworld();
    let mut chunk = ProtoChunk::new(0, 0, &world_gen);
    let stone = Block::STONE.default_state;
    let chest_state = Block::CHEST.default_state;
    // Terrain from before the start, at positions where x, z and the section offset differ.
    chunk.set_block_state(3, 70, 9, Block::GOLD_BLOCK.default_state);
    chunk.set_block_state(9, -60, 3, Block::OBSIDIAN.default_state);
    chunk.set_block_state(15, 300, 0, Block::GLASS.default_state);
    let request = StructureTransformRequest {
        token: 3,
        blocks: true,
        entities: true,
    };
    let mut seen = None;
    place_with_transformers(
        &mut chunk,
        StructureKeys::Igloo,
        request,
        |chunk| {
            chunk.set_block_state(0, 70, 1, stone);
            chunk.set_block_state(1, 70, 1, chest_state);
            chunk.add_block_entity(chest(1));
            chunk.set_block_state(2, 70, 1, stone);
            chunk.add_structure_entity(entity("minecraft:villager", 0.5));
            chunk.add_structure_entity(entity("minecraft:witch", 2.5));
            // Paper places this on the level, past the transformers (Structure.afterPlace).
            chunk.without_structure_transformers(|chunk| {
                chunk.set_block_state(2, 70, 1, Block::SUSPICIOUS_SAND.default_state);
            });
        },
        |batch| {
            seen = Some(batch.clone());
            // Replace the stone, keep the chest with another loot table, remove the witch.
            for block in &mut batch.blocks {
                if block.state == stone.id.as_u16() {
                    block.state = Block::DIAMOND_BLOCK.default_state.id.as_u16();
                }
                if let Some(nbt) = &mut block.block_entity {
                    nbt.put_string("LootTable", "minecraft:chests/simple_dungeon".to_string());
                }
            }
            for entity in &mut batch.entities {
                entity.allowed = entity.nbt.get_string("id") != Some("minecraft:witch");
            }
        },
    );
    let seen = seen.unwrap();
    assert_eq!(seen.token, 3);
    assert_eq!(
        seen.blocks,
        vec![
            TransformBlock {
                pos: BlockPos::new(0, 70, 1),
                state: stone.id.as_u16(),
                block_entity: None,
            },
            TransformBlock {
                pos: BlockPos::new(1, 70, 1),
                state: chest_state.id.as_u16(),
                block_entity: Some(chest(1)),
            },
            TransformBlock {
                pos: BlockPos::new(2, 70, 1),
                state: stone.id.as_u16(),
                block_entity: None,
            },
        ]
    );
    assert_eq!(
        seen.entities,
        vec![
            // Added after the three writes: their transformers come first (Paper calls them
            // inline).
            TransformEntity {
                nbt: entity("minecraft:villager", 0.5),
                allowed: true,
                blocks_before: 3,
            },
            TransformEntity {
                nbt: entity("minecraft:witch", 2.5),
                allowed: true,
                blocks_before: 3,
            },
        ]
    );
    // The region is the chunk before the placement: air there.
    let index = (((70 + 64) * 16 + 1) * 16) as usize;
    assert_eq!(seen.region[index], BlockStateId::AIR.as_u16());
    // ... in `((y - min_y) * 16 + z) * 16 + x` order, the chunk's own state at every position.
    let region_at = |x: i32, y: i32, z: i32| seen.region[(((y + 64) * 16 + z) * 16 + x) as usize];
    for (x, y, z) in [
        (3, 70, 9),
        (9, -60, 3),
        (15, 300, 0),
        (9, 70, 3),
        (0, 70, 0),
    ] {
        assert_eq!(
            region_at(x, y, z),
            chunk.get_block_state(&BlockPos::new(x, y, z).0).as_u16(),
            "region at {x} {y} {z}"
        );
    }
    assert_eq!(
        region_at(3, 70, 9),
        Block::GOLD_BLOCK.default_state.id.as_u16()
    );
    assert_eq!(region_at(9, 70, 3), BlockStateId::AIR.as_u16());

    let at = |x: i32| chunk.get_block_state(&BlockPos::new(x, 70, 1).0);
    assert_eq!(at(0), Block::DIAMOND_BLOCK.default_state.id);
    assert_eq!(at(1), chest_state.id);
    // The untransformed write came last and stays.
    assert_eq!(at(2), Block::SUSPICIOUS_SAND.default_state.id);
    let mut expected_chest = chest(1);
    expected_chest.put_string("LootTable", "minecraft:chests/simple_dungeon".to_string());
    assert_eq!(chunk.pending_block_entities, vec![expected_chest]);
    let entities = chunk.take_pending_structure_entities();
    assert_eq!(entities, vec![entity("minecraft:villager", 0.5)]);
}

/// A piece that fills its box (clipped to the chunk) with one state.
struct Fill {
    piece: crate::generation::structure::structures::StructurePiece,
    state: &'static pumpkin_data::BlockState,
    after_place: bool,
}

impl Fill {
    fn new(min: (i32, i32, i32), max: (i32, i32, i32), block: &Block, after_place: bool) -> Self {
        Self {
            piece: crate::generation::structure::structures::StructurePiece::new(
                crate::generation::structure::piece::StructurePieceType::WoodlandMansion,
                BlockBox::new(min.0, min.1, min.2, max.0, max.1, max.2),
                0,
            ),
            state: block.default_state,
            after_place,
        }
    }
}

impl crate::generation::structure::structures::StructurePieceBase for Fill {
    fn get_structure_piece(&self) -> &crate::generation::structure::structures::StructurePiece {
        &self.piece
    }

    fn get_structure_piece_mut(
        &mut self,
    ) -> &mut crate::generation::structure::structures::StructurePiece {
        &mut self.piece
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn is_after_place(&self) -> bool {
        self.after_place
    }

    fn place(
        &mut self,
        chunk: &mut ProtoChunk,
        _block_registry: &dyn WorldPortalExt,
        _random: &mut pumpkin_util::random::RandomGenerator,
        _seed: i64,
        chunk_box: &BlockBox,
    ) {
        let b = self.piece.bounding_box;
        for x in b.min.x.max(chunk_box.min.x)..=b.max.x.min(chunk_box.max.x) {
            for y in b.min.y..=b.max.y {
                for z in b.min.z.max(chunk_box.min.z)..=b.max.z.min(chunk_box.max.z) {
                    chunk.set_block_state(x, y, z, self.state);
                }
            }
        }
    }
}

/// Stone becomes gold, cobblestone dirt.
fn stone_to_gold_cobble_to_dirt(batch: &mut StructureTransformBatch) {
    for block in &mut batch.blocks {
        if block.state == Block::STONE.default_state.id.as_u16() {
            block.state = Block::GOLD_BLOCK.default_state.id.as_u16();
        } else if block.state == Block::COBBLESTONE.default_state.id.as_u16() {
            block.state = Block::DIRT.default_state.id.as_u16();
        }
    }
}

/// Paper StructureStart.placeInChunk (87-112): `afterPlace` (the mansion's cobblestone
/// foundation, WoodlandMansionStructure.java:52-81) runs on the raw level after the pieces and
/// `discard()`, so the transformers never see its writes, it reads the transformed blocks, and a
/// chunk only its box reaches fires no generate event.
#[test]
fn after_place_runs_past_the_transformers_on_the_transformed_chunk() {
    let world_gen = overworld();
    let events = Recorder {
        transform: Some((StructureKeys::Mansion, stone_to_gold_cobble_to_dirt)),
        ..Recorder::default()
    };
    let mut collector =
        crate::generation::structure::structures::StructurePiecesCollector::default();
    collector.add_piece(Box::new(Fill::new(
        (0, 70, 0),
        (1, 70, 0),
        &Block::STONE,
        false,
    )));
    collector.add_piece(Box::new(Fill::new(
        (0, 69, 0),
        (1, 69, 0),
        &Block::COBBLESTONE,
        true,
    )));
    // Reaches chunk (1, 0), where no real piece is.
    collector.add_piece(Box::new(Fill::new(
        (0, 60, 0),
        (20, 60, 0),
        &Block::COBBLESTONE,
        true,
    )));
    let mut chunk = ProtoChunk::new(0, 0, &world_gen);
    assert!(collector.has_piece_in(
        &crate::generation::structure::structures::StructurePiecesCollector::chunk_box(&chunk)
    ));
    let neighbour = ProtoChunk::new(1, 0, &world_gen);
    assert!(
        !collector.has_piece_in(
            &crate::generation::structure::structures::StructurePiecesCollector::chunk_box(
                &neighbour
            )
        ),
        "an afterPlace box alone fires no generate event"
    );
    let collector = Mutex::new(collector);
    let mut random = pumpkin_util::random::RandomGenerator::Xoroshiro(
        pumpkin_util::random::xoroshiro128::Xoroshiro::from_seed(0),
    );
    crate::generation::structure::transform::place_start_in_chunk(
        &collector,
        &mut chunk,
        &events,
        &mut random,
        0,
        StructureKeys::Mansion,
        Some(StructureTransformRequest {
            token: 7,
            blocks: true,
            entities: true,
        }),
    );
    let at = |x: i32, y: i32| chunk.get_block_state(&BlockPos::new(x, y, 0).0);
    assert_eq!(at(0, 70), Block::GOLD_BLOCK.default_state.id);
    assert_eq!(at(1, 70), Block::GOLD_BLOCK.default_state.id);
    assert_eq!(at(0, 69), Block::COBBLESTONE.default_state.id);
    assert_eq!(at(15, 60), Block::COBBLESTONE.default_state.id);
    let batches = events.batches.lock().unwrap().clone();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].blocks.len(), 2, "only the piece's two writes");
}
