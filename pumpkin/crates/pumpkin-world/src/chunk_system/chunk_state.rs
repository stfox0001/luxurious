use crate::chunk::{
    ChunkData, ChunkHeightmapType, ChunkHeightmaps, ChunkLight, ChunkSections,
    palette::{BiomePalette, BlockPalette},
};
use crate::generation::{biome_coords, proto_chunk::PROTO_ENTITIES_TAG};
use crate::tick::scheduler::ChunkTickScheduler;
use pumpkin_config::lighting::LightingEngineConfig;
use pumpkin_data::dimension::Dimension;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{Block, BlockStateId};
use rustc_hash::FxHashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};

use crate::ProtoChunk;
use crate::level::SyncChunk;

use pumpkin_data::chunk::ChunkStatus;
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use std::sync::Mutex;

#[repr(u8)]
#[derive(Debug, Copy, Clone, Eq, Ord, PartialEq, PartialOrd)]
pub enum StagedChunkEnum {
    None,
    /// Initial empty chunk, ready for biome population
    Empty = 1, // EMPTY STRUCTURE_STARTS STRUCTURE_REFERENCES
    /// Chunk with biomes populated, ready for noise generation
    Biomes,
    StructureStart,
    StructureReferences,
    /// Chunk with terrain noise generated, ready for surface building
    Noise,
    /// Chunk with surface built, ready for carvers
    Surface,
    /// Chunk with carvers applied, ready for features and structures
    Carvers,
    /// Chunk with features and structures, ready for lighting
    Features, // FEATURES
    /// Chunk with lighting calculated, ready for spawning
    Lighting, // INITIALIZE LIGHT
    /// Chunk with mobs spawned, ready for finalization
    Spawn, // SPAWN
    /// Fully generated chunk
    Full,
}

#[expect(clippy::fallible_impl_from)]
impl From<u8> for StagedChunkEnum {
    fn from(v: u8) -> Self {
        match v {
            1 => Self::Empty,
            2 => Self::Biomes,
            3 => Self::StructureStart,
            4 => Self::StructureReferences,
            5 => Self::Noise,
            6 => Self::Surface,
            7 => Self::Carvers,
            8 => Self::Features,
            9 => Self::Lighting,
            10 => Self::Spawn,
            11 => Self::Full,
            _ => panic!(),
        }
    }
}

impl From<ChunkStatus> for StagedChunkEnum {
    fn from(status: ChunkStatus) -> Self {
        match status {
            ChunkStatus::Empty => Self::Empty,
            ChunkStatus::StructureStarts => Self::StructureStart,
            ChunkStatus::StructureReferences => Self::StructureReferences,
            ChunkStatus::Biomes => Self::Biomes,
            ChunkStatus::Terrain => Self::Noise,
            ChunkStatus::Features => Self::Features,
            ChunkStatus::InitializeLight | ChunkStatus::Light => Self::Lighting,
            ChunkStatus::Spawn => Self::Spawn,
            ChunkStatus::Full => Self::Full,
        }
    }
}

#[expect(clippy::fallible_impl_from)]
impl From<StagedChunkEnum> for ChunkStatus {
    fn from(status: StagedChunkEnum) -> Self {
        match status {
            StagedChunkEnum::Empty => Self::Empty,
            StagedChunkEnum::StructureStart => Self::StructureStarts,
            StagedChunkEnum::StructureReferences => Self::StructureReferences,
            StagedChunkEnum::Biomes => Self::Biomes,
            StagedChunkEnum::Noise | StagedChunkEnum::Surface | StagedChunkEnum::Carvers => {
                Self::Terrain
            }
            StagedChunkEnum::Features => Self::Features,
            StagedChunkEnum::Lighting => Self::Light,
            StagedChunkEnum::Spawn => Self::Spawn,
            StagedChunkEnum::Full => Self::Full,
            StagedChunkEnum::None => panic!(),
        }
    }
}

impl StagedChunkEnum {
    #[must_use]
    pub const fn level_to_stage(level: i8) -> Self {
        if level <= 43 {
            Self::Full
        } else if level <= 44 {
            Self::Spawn
        } else if level <= 45 {
            Self::Lighting
        } else if level <= 46 {
            Self::Features
        } else if level <= 47 {
            Self::Carvers
        } else if level <= 48 {
            Self::Surface
        } else {
            Self::None
        }
    }

    /// Total number of state values (0 = None … 11 = Full).
    pub const COUNT: usize = Self::Full as usize + 1;
    pub const FULL_DEPENDENCIES: &'static [Self] = &[
        Self::Full,
        Self::Spawn,
        Self::Lighting,
        Self::Features,
        Self::Carvers,
        Self::Biomes,
    ];
    pub const FULL_RADIUS: i32 = 5;
    #[must_use]
    pub const fn get_direct_radius(self) -> i32 {
        // self exclude
        match self {
            Self::Surface | Self::Features | Self::Lighting | Self::Spawn | Self::Full => 1,
            _ => 0,
        }
    }
    #[must_use]
    pub const fn get_read_radius(self) -> i32 {
        match self {
            Self::Surface => 1,
            _ => self.get_write_radius(),
        }
    }
    #[must_use]
    pub const fn get_write_radius(self) -> i32 {
        // self exclude
        match self {
            Self::Features | Self::Lighting | Self::Spawn => 1,
            _ => 0,
        }
    }
    #[must_use]
    pub const fn get_direct_dependencies(self) -> &'static [Self] {
        match self {
            // In vanilla StructureStart is first, but since it needs the biome in Vanilla it gets computed in StructureStart and
            // the Biome Step, this should be more efficient
            Self::Biomes => &[Self::Empty],
            Self::StructureStart => &[Self::Biomes],
            Self::StructureReferences => &[
                Self::StructureStart,
                Self::StructureStart,
                Self::StructureStart,
                Self::StructureStart,
                Self::StructureStart,
                Self::StructureStart,
                Self::StructureStart,
                Self::StructureStart,
                Self::StructureStart,
            ],
            Self::Noise => &[Self::StructureReferences],
            Self::Surface => &[Self::Noise, Self::Biomes],
            Self::Carvers => &[Self::Surface],
            Self::Features => &[Self::Carvers, Self::Carvers],
            Self::Lighting => &[Self::Features, Self::Features],
            Self::Spawn => &[Self::Lighting, Self::Lighting],
            Self::Full => &[Self::Spawn, Self::Spawn],
            _ => panic!(),
        }
    }
}

pub enum Chunk {
    Level(SyncChunk),
    Proto(Box<ProtoChunk>),
}

impl Chunk {
    #[must_use]
    pub fn get_stage_id(&self) -> u8 {
        match self {
            Self::Proto(data) => data.stage_id(),
            Self::Level(_) => StagedChunkEnum::Full as u8,
        }
    }
    pub fn get_proto_chunk_mut(&mut self) -> &mut ProtoChunk {
        match self {
            Self::Level(_) => panic!("chunk isn't a ProtoChunk"),
            Self::Proto(chunk) => chunk,
        }
    }
    #[must_use]
    pub fn get_proto_chunk(&self) -> &ProtoChunk {
        match self {
            Self::Level(_) => panic!("chunk isn't a ProtoChunk"),
            Self::Proto(chunk) => chunk,
        }
    }

    fn build_level_sections(proto_chunk: &ProtoChunk, dimension: &Dimension) -> ChunkSections {
        let total_sections = dimension.height as usize / BlockPalette::SIZE;
        let biome_min_y = biome_coords::from_block(dimension.min_y);
        let block_sections = (0..total_sections)
            .map(|section_index| {
                if section_index * BlockPalette::VOLUME >= proto_chunk.flat_block_map.len() {
                    return BlockPalette::Homogeneous(BlockStateId::AIR);
                }
                BlockPalette::from_fn(|x, y, z| {
                    let y = section_index * BlockPalette::SIZE + y;
                    proto_chunk.get_block_state_raw(x as i32, y as i32, z as i32)
                })
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let biome_sections = (0..total_sections)
            .map(|section_index| {
                BiomePalette::from_fn(|x, y, z| {
                    let y = section_index * BiomePalette::SIZE + y;
                    proto_chunk.get_biome_id(x as i32, biome_min_y + y as i32, z as i32)
                })
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();

        ChunkSections::from_palettes(block_sections, biome_sections, dimension.min_y)
    }

    /// Marks the water above generated magma and soul sand in vanilla's `PostProcessing` list,
    /// so that it becomes a bubble column once the chunk is in the world. The blocks of the
    /// chunk and the random order of its generation stay as they are.
    fn mark_bubble_columns(sections: &[BlockPalette], tags: &mut NbtCompound) {
        fn supports_column(state: BlockStateId) -> bool {
            let block = state.to_block();
            block.has_tag(&tag::Block::MINECRAFT_ENABLES_BUBBLE_COLUMN_PUSH_UP)
                || block.has_tag(&tag::Block::MINECRAFT_ENABLES_BUBBLE_COLUMN_DRAG_DOWN)
        }
        const SIZE: usize = BlockPalette::SIZE;

        let water = Block::WATER.default_state.id;
        let mut marks: Vec<Vec<NbtTag>> = vec![Vec::new(); sections.len()];
        for (index, section) in sections.iter().enumerate() {
            if !section.contains_matching(supports_column) {
                continue;
            }
            for y in 0..SIZE {
                let (above_index, above_y) = if y + 1 == SIZE {
                    (index + 1, 0)
                } else {
                    (index, y + 1)
                };
                let Some(above) = sections.get(above_index) else {
                    continue;
                };
                for z in 0..SIZE {
                    for x in 0..SIZE {
                        if above.get(x, above_y, z) == water
                            && supports_column(section.get(x, y, z))
                        {
                            let offset = x | above_y << 4 | z << 8;
                            marks[above_index].push(NbtTag::Short(offset as i16));
                        }
                    }
                }
            }
        }
        if marks.iter().all(Vec::is_empty) {
            return;
        }
        for (index, section) in tags
            .get_list("PostProcessing")
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            if let (Some(marks), Some(stored)) = (marks.get_mut(index), section.extract_list()) {
                marks.extend(stored.iter().cloned());
            }
        }
        tags.put_list(
            "PostProcessing",
            marks.into_iter().map(NbtTag::List).collect(),
        );
    }

    fn build_level_heightmaps(proto_chunk: &ProtoChunk, min_y: i32) -> ChunkHeightmaps {
        let mut heightmaps = ChunkHeightmaps::default();
        for x in 0..16 {
            for z in 0..16 {
                let source_index = x * 16 + z;
                for (heightmap_type, height) in [
                    (
                        ChunkHeightmapType::WorldSurface,
                        proto_chunk.flat_surface_height_map[source_index],
                    ),
                    (
                        ChunkHeightmapType::MotionBlocking,
                        proto_chunk.flat_motion_blocking_height_map[source_index],
                    ),
                    (
                        ChunkHeightmapType::MotionBlockingNoLeaves,
                        proto_chunk.flat_motion_blocking_no_leaves_height_map[source_index],
                    ),
                    (
                        ChunkHeightmapType::OceanFloor,
                        proto_chunk.flat_ocean_floor_height_map[source_index],
                    ),
                ] {
                    heightmaps.set(heightmap_type, x as i32, z as i32, i32::from(height), min_y);
                }
            }
        }
        heightmaps
    }

    #[allow(clippy::too_many_lines)]
    pub fn upgrade_to_level_chunk(
        &mut self,
        dimension: &Dimension,
        lighting_config: &LightingEngineConfig,
    ) {
        // Take ownership of the ProtoChunk by temporarily replacing with a dummy value
        // This allows us to move the light data instead of cloning it
        let proto_chunk_box = match std::mem::replace(
            self,
            Self::Level(Arc::new(ChunkData {
                section: ChunkSections::new(0, 0),
                heightmap: Mutex::default(),
                x: 0,
                z: 0,
                block_ticks: ChunkTickScheduler::default(),
                fluid_ticks: ChunkTickScheduler::default(),
                pending_block_entities: Mutex::default(),
                light_engine: Mutex::new(ChunkLight::default()),
                light_populated: AtomicBool::new(false),
                status: ChunkStatus::Empty,
                blending_data: None,
                dirty: AtomicBool::new(false),
                inhabited_time: AtomicU64::new(0),
                custom_data: Mutex::new(NbtCompound::new()),
                preserved_tags: Mutex::new(NbtCompound::new()),
                structure_spawn_bounds: std::sync::OnceLock::new(),
                needs_decoration: std::sync::atomic::AtomicBool::new(false),
            })),
        ) {
            Self::Proto(proto) => proto,
            Self::Level(_) => panic!("Cannot upgrade a Level chunk"),
        };

        let mut proto_chunk = *proto_chunk_box;

        let sections = Self::build_level_sections(&proto_chunk, dimension);
        let heightmaps = Self::build_level_heightmaps(&proto_chunk, dimension.min_y);

        let mut preserved_tags = std::mem::take(&mut proto_chunk.stored.preserved_tags);
        let structure_entities = proto_chunk.take_pending_structure_entities();
        if !structure_entities.is_empty() {
            preserved_tags.put_list(
                PROTO_ENTITIES_TAG,
                structure_entities
                    .into_iter()
                    .map(NbtTag::Compound)
                    .collect(),
            );
        }

        // Move the light data instead of cloning it
        // By taking ownership of proto_chunk, we can move the light data directly
        // This prevents keeping duplicate lighting data in memory
        let light_data = proto_chunk.light;

        // Only mark lit if past the lighting stage, and the lighting config is "default" ("full" and "dark" modes skip proper lighting)
        let is_lit = proto_chunk.stage >= StagedChunkEnum::Lighting
            && *lighting_config == LightingEngineConfig::Default;

        // Convert pending block entities from structure generation to actual block entities
        let mut pending_block_entities = FxHashMap::default();
        for nbt in proto_chunk.pending_block_entities {
            if let Some(x) = nbt.get_int("x")
                && let Some(y) = nbt.get_int("y")
                && let Some(z) = nbt.get_int("z")
            {
                pending_block_entities
                    .insert(pumpkin_util::math::position::BlockPos::new(x, y, z), nbt);
            }
        }

        let structure_spawn_bounds = if proto_chunk.stage >= StagedChunkEnum::StructureReferences {
            let bounds = crate::chunk::ChunkStructureBounds::from_collectors(
                proto_chunk.x,
                proto_chunk.z,
                proto_chunk
                    .structure_starts
                    .iter()
                    .map(|(k, inst)| {
                        let col = match inst {
                            crate::generation::structure::structures::StructureInstance::Start(
                                pos,
                            ) => pos.collector.as_ref(),
                            crate::generation::structure::structures::StructureInstance::Reference(
                                col,
                            ) => col.as_ref(),
                        };
                        (*k, col)
                    })
                    .chain(
                        proto_chunk
                            .structure_references
                            .iter()
                            .map(|(k, col)| (*k, col.as_ref())),
                    ),
            );
            std::sync::OnceLock::from(bounds)
        } else {
            std::sync::OnceLock::new()
        };

        // Paper sets needsDecoration only in the LevelChunk(ServerLevel, ProtoChunk, ..)
        // constructor, i.e. when the chunk reaches FULL in this load. A chunk stored
        // as full (was_full, e.g. the relight downgrade) is not new, and a save-only
        // upgrade of an unfinished proto is never published.
        let needs_decoration =
            !proto_chunk.stored.was_full && proto_chunk.stage == StagedChunkEnum::Full;
        if needs_decoration {
            Self::mark_bubble_columns(
                &sections
                    .block_sections
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                &mut preserved_tags,
            );
        }

        let chunk = ChunkData {
            light_engine: Mutex::new(light_data),
            light_populated: AtomicBool::new(is_lit),
            section: sections,
            heightmap: Mutex::new(heightmaps),
            x: proto_chunk.x,
            z: proto_chunk.z,
            dirty: AtomicBool::new(true),
            block_ticks: ChunkTickScheduler::from_iter(proto_chunk.stored.block_ticks),
            fluid_ticks: ChunkTickScheduler::from_iter(proto_chunk.fluid_ticks),
            pending_block_entities: Mutex::new(pending_block_entities),
            status: if proto_chunk.stored.was_full {
                ChunkStatus::Full
            } else {
                proto_chunk.stage.into()
            },
            blending_data: proto_chunk.blending_data,
            inhabited_time: AtomicU64::new(proto_chunk.stored.inhabited_time),
            custom_data: Mutex::new(proto_chunk.stored.custom_data),
            preserved_tags: Mutex::new(preserved_tags),
            structure_spawn_bounds,
            needs_decoration: AtomicBool::new(needs_decoration),
        };

        *self = Self::Level(Arc::new(chunk));
    }
}

#[cfg(test)]
mod tests {
    use super::{Block, BlockPalette, BlockStateId, Chunk, NbtCompound, NbtTag, StagedChunkEnum};

    #[test]
    fn water_above_generated_magma_is_marked() {
        let state = |x: usize, y: usize, z: usize| match (x, y, z) {
            // Magma at the top of the lower section and soul sand inside it, one under a plant.
            (3, 15, 2) => Block::MAGMA_BLOCK.default_state.id,
            (1, 4, 7) | (2, 4, 7) => Block::SOUL_SAND.default_state.id,
            (2, 5, 7) => Block::SEAGRASS.default_state.id,
            _ => Block::WATER.default_state.id,
        };
        let sections = [
            BlockPalette::from_fn(state),
            BlockPalette::from_fn(|_, _, _| Block::WATER.default_state.id),
        ];
        let mut tags = NbtCompound::new();
        Chunk::mark_bubble_columns(&sections, &mut tags);
        let marks: Vec<Vec<i16>> = tags
            .get_list("PostProcessing")
            .unwrap()
            .iter()
            .map(|section| {
                let section = section.extract_list().unwrap();
                section.iter().filter_map(NbtTag::extract_short).collect()
            })
            .collect();
        assert_eq!(marks, [vec![1 | 5 << 4 | 7 << 8], vec![3 | 2 << 8]]);

        let mut tags = NbtCompound::new();
        Chunk::mark_bubble_columns(&[BlockPalette::Homogeneous(BlockStateId::AIR)], &mut tags);
        assert!(tags.is_empty());
    }

    #[test]
    fn surface_reads_neighbor_biomes_without_owning_neighbors() {
        assert_eq!(StagedChunkEnum::Surface.get_direct_radius(), 1);
        assert_eq!(StagedChunkEnum::Surface.get_read_radius(), 1);
        assert_eq!(StagedChunkEnum::Surface.get_write_radius(), 0);
        assert_eq!(
            StagedChunkEnum::Surface.get_direct_dependencies(),
            &[StagedChunkEnum::Noise, StagedChunkEnum::Biomes]
        );
    }
}
