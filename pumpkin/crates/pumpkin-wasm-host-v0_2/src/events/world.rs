use crate::pumpkin::plugin::event::ChunkUnloadEvent as ChunkUnloadEventData;
use crate::pumpkin::plugin::event::EntitiesLoadEvent as EntitiesLoadEventData;
use crate::pumpkin::plugin::event::EntitiesUnloadEvent as EntitiesUnloadEventData;
use pumpkin_core::plugin::world::ChunkUnloadEvent;
use pumpkin_core::plugin::world::EntitiesLoadEvent;
use pumpkin_core::plugin::world::EntitiesUnloadEvent;
use std::sync::Arc;

use crate::{
    events::{
        CleanupEvent, ToFromWasmEvent,
        block::{from_wasm_block_states, to_wasm_block_states},
        consume_world, from_wasm_block_position, to_wasm_block_position,
    },
    pumpkin::plugin::event::{
        ChunkLoadEvent as ChunkLoadEventData, ChunkSaveEvent as ChunkSaveEventData,
        ChunkSendEvent as ChunkSendEventData, SpawnChangeEvent as SpawnChangeEventData,
        ThunderChangeEvent as ThunderChangeEventData, WeatherChangeEvent as WeatherChangeEventData,
        WorldLoadEvent as WorldLoadEventData, WorldUnloadEvent as WorldUnloadEventData,
    },
};
use pumpkin_core::plugin::world::{
    chunk_load::ChunkLoad, chunk_save::ChunkSave, chunk_send::ChunkSend,
    spawn_change::SpawnChangeEvent,
};
use pumpkin_wasm_host_common::state::PluginHostState;

impl ToFromWasmEvent for SpawnChangeEvent {
    type Wit = SpawnChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Self::Wit {
            target_world: world,
            previous_position: to_wasm_block_position(self.previous_position),
            previous_yaw: self.previous_yaw,
            previous_pitch: self.previous_pitch,
            new_position: to_wasm_block_position(self.new_position),
            new_yaw: self.new_yaw,
            new_pitch: self.new_pitch,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            previous_position: from_wasm_block_position(data.previous_position),
            previous_yaw: data.previous_yaw,
            previous_pitch: data.previous_pitch,
            new_position: from_wasm_block_position(data.new_position),
            new_yaw: data.new_yaw,
            new_pitch: data.new_pitch,
        }
    }
}

impl ToFromWasmEvent for ChunkLoad {
    type Wit = ChunkLoadEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            chunk_x: self.chunk_pos.x,
            chunk_z: self.chunk_pos.y,
            is_new_chunk: self.is_new_chunk,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct ChunkLoad from WASM")
    }
}

impl ToFromWasmEvent for ChunkSave {
    type Wit = ChunkSaveEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        let (chunk_x, chunk_z) = self
            .chunk
            .try_read()
            .map_or((0, 0), |guard| (guard.x, guard.z));

        Self::Wit {
            target_world,
            chunk_x,
            chunk_z,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        let world = consume_world(state, &data.target_world);
        let chunk_data = pumpkin_world::chunk::ChunkData {
            section: pumpkin_world::chunk::ChunkSections::new(24, -64),
            heightmap: std::sync::Mutex::new(pumpkin_world::chunk::ChunkHeightmaps::default()),
            x: data.chunk_x,
            z: data.chunk_z,
            block_ticks: pumpkin_world::tick::scheduler::ChunkTickScheduler::default(),
            fluid_ticks: pumpkin_world::tick::scheduler::ChunkTickScheduler::default(),
            pending_block_entities: std::sync::Mutex::new(std::collections::HashMap::default()),
            light_engine: std::sync::Mutex::new(pumpkin_world::chunk::ChunkLight::default()),
            light_populated: std::sync::atomic::AtomicBool::new(false),
            status: pumpkin_data::chunk::ChunkStatus::Empty,
            blending_data: None,
            dirty: std::sync::atomic::AtomicBool::new(false),
            inhabited_time: std::sync::atomic::AtomicU64::new(0),
            custom_data: std::sync::Mutex::new(pumpkin_nbt::compound::NbtCompound::new()),
            preserved_tags: std::sync::Mutex::new(pumpkin_nbt::compound::NbtCompound::new()),
            structure_spawn_bounds: std::sync::OnceLock::new(),
            needs_decoration: std::sync::atomic::AtomicBool::new(false),
        };
        Self {
            world,
            chunk: Arc::new(tokio::sync::RwLock::new(chunk_data)),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for ChunkSend {
    type Wit = ChunkSendEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Self::Wit {
            target_world,
            chunk_x: self.chunk.x,
            chunk_z: self.chunk.z,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        let world = consume_world(state, &data.target_world);
        let chunk_data = pumpkin_world::chunk::ChunkData {
            section: pumpkin_world::chunk::ChunkSections::new(24, -64),
            heightmap: std::sync::Mutex::new(pumpkin_world::chunk::ChunkHeightmaps::default()),
            x: data.chunk_x,
            z: data.chunk_z,
            block_ticks: pumpkin_world::tick::scheduler::ChunkTickScheduler::default(),
            fluid_ticks: pumpkin_world::tick::scheduler::ChunkTickScheduler::default(),
            pending_block_entities: std::sync::Mutex::new(std::collections::HashMap::default()),
            light_engine: std::sync::Mutex::new(pumpkin_world::chunk::ChunkLight::default()),
            light_populated: std::sync::atomic::AtomicBool::new(false),
            status: pumpkin_data::chunk::ChunkStatus::Empty,
            blending_data: None,
            dirty: std::sync::atomic::AtomicBool::new(false),
            inhabited_time: std::sync::atomic::AtomicU64::new(0),
            custom_data: std::sync::Mutex::new(pumpkin_nbt::compound::NbtCompound::new()),
            preserved_tags: std::sync::Mutex::new(pumpkin_nbt::compound::NbtCompound::new()),
            structure_spawn_bounds: std::sync::OnceLock::new(),
            needs_decoration: std::sync::atomic::AtomicBool::new(false),
        };
        Self {
            world,
            chunk: Arc::new(chunk_data),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::weather_change::WeatherChangeEvent
{
    type Wit = WeatherChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Self::Wit {
            target_world,
            to_weather_state: self.to_weather_state,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            to_weather_state: data.to_weather_state,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::weather_change::ThunderChangeEvent
{
    type Wit = ThunderChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Self::Wit {
            target_world,
            to_thunder_state: self.to_thunder_state,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            to_thunder_state: data.to_thunder_state,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::world::world_load::WorldLoadEvent {
    type Wit = WorldLoadEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Self::Wit { target_world }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::world::world_load::WorldUnloadEvent {
    type Wit = WorldUnloadEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Self::Wit {
            target_world,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::async_structure_generate::AsyncStructureGenerateEvent
{
    type Wit = crate::pumpkin::plugin::event::AsyncStructureGenerateEvent;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        use crate::pumpkin::plugin::event::StructureGenerateCause as Wit;
        use pumpkin_core::plugin::api::events::world::async_structure_generate::StructureGenerateCause;
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            is_async: self.is_async,
            cause: match self.cause {
                StructureGenerateCause::Command => Wit::Command,
                StructureGenerateCause::WorldGeneration => Wit::WorldGeneration,
                StructureGenerateCause::Custom => Wit::Custom,
            },
            structure: self.structure.clone(),
            min: to_wasm_block_position(self.min),
            max: to_wasm_block_position(self.max),
            chunk_x: self.chunk_x,
            chunk_z: self.chunk_z,
            transform_token: self.transform_token,
            transform_blocks: self.transform_blocks,
            transform_entities: self.transform_entities,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        use crate::pumpkin::plugin::event::StructureGenerateCause as Wit;
        use pumpkin_core::plugin::api::events::world::async_structure_generate::StructureGenerateCause;
        Self {
            world: consume_world(state, &data.target_world),
            is_async: data.is_async,
            cause: match data.cause {
                Wit::Command => StructureGenerateCause::Command,
                Wit::WorldGeneration => StructureGenerateCause::WorldGeneration,
                Wit::Custom => StructureGenerateCause::Custom,
            },
            structure: data.structure,
            min: from_wasm_block_position(data.min),
            max: from_wasm_block_position(data.max),
            chunk_x: data.chunk_x,
            chunk_z: data.chunk_z,
            transform_token: data.transform_token,
            transform_blocks: data.transform_blocks,
            transform_entities: data.transform_entities,
        }
    }

    /// Not cancellable; the plugin that keeps transformers writes back its token.
    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.transform_token = data.transform_token;
        self.transform_blocks = data.transform_blocks;
        self.transform_entities = data.transform_entities;
    }
}

fn structure_nbt_bytes(nbt: &pumpkin_nbt::compound::NbtCompound) -> Vec<u8> {
    pumpkin_nbt::Nbt::new(String::new(), nbt.clone())
        .write()
        .to_vec()
}

fn structure_nbt(bytes: &[u8]) -> Option<pumpkin_nbt::compound::NbtCompound> {
    let mut cursor = std::io::Cursor::new(bytes);
    let mut reader = pumpkin_nbt::deserializer::NbtReadHelperJava::new(
        pumpkin_nbt::deserializer::NbtStreamReader(&mut cursor),
    );
    pumpkin_nbt::Nbt::read(&mut reader)
        .ok()
        .map(|nbt| nbt.root_tag)
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::structure_transform::StructureTransformEvent
{
    type Wit = crate::pumpkin::plugin::event::StructureTransformEvent;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        use crate::pumpkin::plugin::event::{StructureTransformBlock, StructureTransformEntity};
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let batch = &self.batch;
        Self::Wit {
            target_world,
            is_async: self.is_async,
            token: batch.token,
            structure: batch
                .structure
                .map(pumpkin_core::world::structure_events::structure_id)
                .unwrap_or_default(),
            chunk_x: batch.chunk_x,
            chunk_z: batch.chunk_z,
            min_y: batch.min_y,
            region: batch.region.clone(),
            blocks: batch
                .blocks
                .iter()
                .map(|block| StructureTransformBlock {
                    pos: to_wasm_block_position(block.pos),
                    state: block.state,
                    block_entity: block.block_entity.as_ref().map(structure_nbt_bytes),
                })
                .collect(),
            entities: batch
                .entities
                .iter()
                .map(|entity| StructureTransformEntity {
                    nbt: structure_nbt_bytes(&entity.nbt),
                    allowed: entity.allowed,
                    blocks_before: entity.blocks_before,
                })
                .collect(),
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        use pumpkin_world::generation::structure::transform::{
            StructureTransformBatch, TransformBlock, TransformEntity,
        };
        Self {
            world: consume_world(state, &data.target_world),
            is_async: data.is_async,
            batch: StructureTransformBatch {
                token: data.token,
                structure: pumpkin_data::structures::StructureKeys::from_name(
                    data.structure
                        .strip_prefix("minecraft:")
                        .unwrap_or(&data.structure),
                ),
                chunk_x: data.chunk_x,
                chunk_z: data.chunk_z,
                min_y: data.min_y,
                region: data.region,
                blocks: data
                    .blocks
                    .into_iter()
                    .map(|block| TransformBlock {
                        pos: from_wasm_block_position(block.pos),
                        state: block.state,
                        block_entity: block.block_entity.as_deref().and_then(structure_nbt),
                    })
                    .collect(),
                entities: data
                    .entities
                    .into_iter()
                    .filter_map(|entity| {
                        Some(TransformEntity {
                            nbt: structure_nbt(&entity.nbt)?,
                            allowed: entity.allowed,
                            blocks_before: entity.blocks_before,
                        })
                    })
                    .collect(),
            },
        }
    }

    /// The answer of the transformers: states, block entities and entities, entry by entry. A
    /// list of another length (a handler that broke it) or NBT that does not parse is ignored.
    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        let batch = &mut self.batch;
        if data.blocks.len() == batch.blocks.len() {
            for (block, answer) in batch.blocks.iter_mut().zip(data.blocks) {
                block.state = answer.state;
                let previous = block.block_entity.take();
                block.block_entity = answer
                    .block_entity
                    .and_then(|bytes| structure_nbt(&bytes).or(previous));
            }
        }
        if data.entities.len() == batch.entities.len() {
            for (entity, answer) in batch.entities.iter_mut().zip(data.entities) {
                entity.allowed = answer.allowed;
                if let Some(nbt) = structure_nbt(&answer.nbt) {
                    entity.nbt = nbt;
                }
            }
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::async_structure_spawn::AsyncStructureSpawnEvent
{
    type Wit = crate::pumpkin::plugin::event::AsyncStructureSpawnEvent;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            structure: self.structure.clone(),
            min: to_wasm_block_position(self.min),
            max: to_wasm_block_position(self.max),
            chunk_x: self.chunk_x,
            chunk_z: self.chunk_z,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            structure: data.structure,
            min: from_wasm_block_position(data.min),
            max: from_wasm_block_position(data.max),
            chunk_x: data.chunk_x,
            chunk_z: data.chunk_z,
            cancelled: data.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::chunk_populate::ChunkPopulateEvent
{
    type Wit = crate::pumpkin::plugin::event::ChunkPopulateEvent;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            chunk_x: self.chunk_pos.x,
            chunk_z: self.chunk_pos.y,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            chunk_pos: pumpkin_util::math::vector2::Vector2::new(data.chunk_x, data.chunk_z),
            cancelled: data.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }
}

impl ToFromWasmEvent for ChunkUnloadEvent {
    type Wit = ChunkUnloadEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            chunk_x: self.chunk_x,
            chunk_z: self.chunk_z,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct ChunkUnloadEvent from WASM")
    }
}

impl ToFromWasmEvent for EntitiesLoadEvent {
    type Wit = EntitiesLoadEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            chunk_x: self.chunk_x,
            chunk_z: self.chunk_z,
            entity_ids: self.entity_ids.clone(),
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntitiesLoadEvent from WASM")
    }
}

impl ToFromWasmEvent for EntitiesUnloadEvent {
    type Wit = EntitiesUnloadEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            chunk_x: self.chunk_x,
            chunk_z: self.chunk_z,
            entity_ids: self.entity_ids.clone(),
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntitiesUnloadEvent from WASM")
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::world::generic_game::GenericGameEvent {
    type Wit = crate::pumpkin::plugin::event::GenericGameEvent;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            event_id: self.event_key.clone(),
            pos: (self.position.x, self.position.y, self.position.z),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            event_key: data.event_id,
            position: pumpkin_util::math::vector3::Vector3::new(data.pos.0, data.pos.1, data.pos.2),
            cancelled: data.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::loot_generate::LootGenerateEvent
{
    type Wit = crate::pumpkin::plugin::event::LootGenerateEvent;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            loot_table: self.loot_table.clone(),
            target_world: self.world.as_ref().map(|world| {
                state
                    .add(world.clone())
                    .expect("failed to add world resource")
            }),
            pos: self.block_pos.map(to_wasm_block_position),
            entity_id: self.entity_id,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            loot_table: data.loot_table,
            world: data
                .target_world
                .as_ref()
                .map(|world| consume_world(state, world)),
            block_pos: data.pos.map(from_wasm_block_position),
            entity_id: data.entity_id,
            cancelled: data.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::portal_create::PortalCreateEvent
{
    type Wit = crate::pumpkin::plugin::event::PortalCreateEvent;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            pos: to_wasm_block_position(self.block_pos),
            portal_type: format!("{:?}", self.portal_type),
            reason: format!("{:?}", self.reason),
            entity_id: self
                .entity
                .as_ref()
                .map(|entity| entity.get_entity().entity_id),
            blocks: to_wasm_block_states(&self.blocks),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PortalCreateEvent from WASM");
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.blocks = from_wasm_block_states(&data.blocks);
        self.cancelled = data.cancelled;
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::structure_grow::StructureGrowEvent
{
    type Wit = crate::pumpkin::plugin::event::StructureGrowEvent;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let player = self
            .player
            .as_ref()
            .map(|p| state.add(p.clone()).expect("failed to add player resource"));
        Self::Wit {
            target_world,
            pos: to_wasm_block_position(self.block_pos),
            species: format!("{:?}", self.species),
            bone_meal: self.bone_meal,
            player,
            blocks: to_wasm_block_states(&self.blocks),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct StructureGrowEvent from WASM");
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.blocks = from_wasm_block_states(&data.blocks);
        self.cancelled = data.cancelled;
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::world::time_skip::TimeSkipEvent {
    type Wit = crate::pumpkin::plugin::event::TimeSkipEvent;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            skip_amount: self.skip_amount,
            target_world: self.world.as_ref().map(|world| {
                state
                    .add(world.clone())
                    .expect("failed to add world resource")
            }),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            skip_amount: data.skip_amount,
            world: data
                .target_world
                .as_ref()
                .map(|world| consume_world(state, world)),
            cancelled: data.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.skip_amount = data.skip_amount;
        self.cancelled = data.cancelled;
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::world::world_init::WorldInitEvent {
    type Wit = crate::pumpkin::plugin::event::WorldInitEvent;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Self::Wit { target_world }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::world::world_save::WorldSaveEvent {
    type Wit = crate::pumpkin::plugin::event::WorldSaveEvent;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            world_name: self.world_name.clone(),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, _state: &mut PluginHostState) -> Self {
        Self {
            world_name: data.world_name,
            cancelled: data.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::lightning_strike::LightningStrikeEvent
{
    type Wit = crate::pumpkin::plugin::event::LightningStrikeEvent;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            position: crate::events::to_wasm_position(self.position),
            is_effect: self.is_effect,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            position: crate::events::from_wasm_position(data.position),
            is_effect: data.is_effect,
            cancelled: data.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }
}
