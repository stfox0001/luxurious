use std::sync::Arc;

use crate::{
    events::{
        ToFromWasmEvent, cleanup_event, consume_world, from_wasm_block_position,
        to_wasm_block_position,
    },
    pumpkin::plugin::event::{
        ChunkLoadEventData, ChunkSaveEventData, ChunkSendEventData, Event, SpawnChangeEventData,
        ThunderChangeEventData, WeatherChangeEventData, WorldLoadEventData, WorldUnloadEventData,
    },
};
use pumpkin_core::plugin::world::{
    chunk_load::ChunkLoad, chunk_save::ChunkSave, chunk_send::ChunkSend,
    spawn_change::SpawnChangeEvent, structure_grow::TreeType,
};
use pumpkin_wasm_host_common::state::PluginHostState;

impl ToFromWasmEvent for SpawnChangeEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Event::SpawnChangeEvent(SpawnChangeEventData {
            target_world: world,
            previous_position: to_wasm_block_position(self.previous_position),
            previous_yaw: self.previous_yaw,
            previous_pitch: self.previous_pitch,
            new_position: to_wasm_block_position(self.new_position),
            new_yaw: self.new_yaw,
            new_pitch: self.new_pitch,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::SpawnChangeEvent(data) => Self {
                world: consume_world(state, &data.target_world),
                previous_position: from_wasm_block_position(data.previous_position),
                previous_yaw: data.previous_yaw,
                previous_pitch: data.previous_pitch,
                new_position: from_wasm_block_position(data.new_position),
                new_yaw: data.new_yaw,
                new_pitch: data.new_pitch,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for ChunkLoad {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Event::ChunkLoadEvent(ChunkLoadEventData {
            target_world,
            chunk_x: self.chunk_pos.x,
            chunk_z: self.chunk_pos.y,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct ChunkLoad from WASM")
    }
}

impl ToFromWasmEvent for ChunkSave {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        let (chunk_x, chunk_z) = self
            .chunk
            .try_read()
            .map_or((0, 0), |guard| (guard.x, guard.z));
        Event::ChunkSaveEvent(ChunkSaveEventData {
            target_world,
            chunk_x,
            chunk_z,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::ChunkSaveEvent(data) => {
                let world = consume_world(state, &data.target_world);
                let chunk_data = pumpkin_world::chunk::ChunkData {
                    section: pumpkin_world::chunk::ChunkSections::new(24, -64),
                    heightmap: std::sync::Mutex::new(
                        pumpkin_world::chunk::ChunkHeightmaps::default(),
                    ),
                    x: data.chunk_x,
                    z: data.chunk_z,
                    block_ticks: pumpkin_world::tick::scheduler::ChunkTickScheduler::default(),
                    fluid_ticks: pumpkin_world::tick::scheduler::ChunkTickScheduler::default(),
                    pending_block_entities: std::sync::Mutex::new(
                        std::collections::HashMap::default(),
                    ),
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
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for ChunkSend {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Event::ChunkSendEvent(ChunkSendEventData {
            target_world,
            chunk_x: self.chunk.x,
            chunk_z: self.chunk.z,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::ChunkSendEvent(data) => {
                let world = consume_world(state, &data.target_world);
                let chunk_data = pumpkin_world::chunk::ChunkData {
                    section: pumpkin_world::chunk::ChunkSections::new(24, -64),
                    heightmap: std::sync::Mutex::new(
                        pumpkin_world::chunk::ChunkHeightmaps::default(),
                    ),
                    x: data.chunk_x,
                    z: data.chunk_z,
                    block_ticks: pumpkin_world::tick::scheduler::ChunkTickScheduler::default(),
                    fluid_ticks: pumpkin_world::tick::scheduler::ChunkTickScheduler::default(),
                    pending_block_entities: std::sync::Mutex::new(
                        std::collections::HashMap::default(),
                    ),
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
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::weather_change::WeatherChangeEvent
{
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Event::WeatherChangeEvent(WeatherChangeEventData {
            target_world,
            to_weather_state: self.to_weather_state,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::WeatherChangeEvent(data) => Self {
                world: consume_world(state, &data.target_world),
                to_weather_state: data.to_weather_state,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::weather_change::ThunderChangeEvent
{
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Event::ThunderChangeEvent(ThunderChangeEventData {
            target_world,
            to_thunder_state: self.to_thunder_state,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::ThunderChangeEvent(data) => Self {
                world: consume_world(state, &data.target_world),
                to_thunder_state: data.to_thunder_state,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::world::world_load::WorldLoadEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Event::WorldLoadEvent(WorldLoadEventData { target_world })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::WorldLoadEvent(data) => Self {
                world: consume_world(state, &data.target_world),
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::world::world_load::WorldUnloadEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Event::WorldUnloadEvent(WorldUnloadEventData {
            target_world,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::WorldUnloadEvent(data) => Self {
                world: consume_world(state, &data.target_world),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

/// v0.1 has only a world name and one position: the minimum corner of the area. It cannot be
/// cancelled (Paper's event is not cancellable).
impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::async_structure_generate::AsyncStructureGenerateEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::AsyncStructureGenerateEvent(crate::pumpkin::plugin::event::AsyncStructureGenerateEventData {
            world_name: self.world.unique_name(),
            structure_name: self.structure.clone(),
            pos: to_wasm_block_position(self.min),
            cancelled: false,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::AsyncStructureGenerateEvent(_) => {
                panic!("Cannot construct AsyncStructureGenerateEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
    }
}

/// v0.1 has only a world name and one position: the minimum corner of the start's box.
impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::async_structure_spawn::AsyncStructureSpawnEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::AsyncStructureSpawnEvent(
            crate::pumpkin::plugin::event::AsyncStructureSpawnEventData {
                world_name: self.world.unique_name(),
                structure_name: self.structure.clone(),
                pos: to_wasm_block_position(self.min),
                cancelled: self.cancelled,
            },
        )
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::AsyncStructureSpawnEvent(_) => {
                panic!("Cannot construct AsyncStructureSpawnEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::AsyncStructureSpawnEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::chunk_populate::ChunkPopulateEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::ChunkPopulateEvent(crate::pumpkin::plugin::event::ChunkPopulateEventData {
            chunk_x: self.chunk_pos.x,
            chunk_z: self.chunk_pos.y,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        // The v0.1 record carries no world; apply_wasm_event is used instead.
        panic!("Cannot construct ChunkPopulateEvent from WASM")
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::ChunkPopulateEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::world::chunk_unload::ChunkUnloadEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::ChunkUnloadEvent(crate::pumpkin::plugin::event::ChunkUnloadEventData {
            chunk_x: self.chunk_x,
            chunk_z: self.chunk_z,
            cancelled: false,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct ChunkUnloadEvent from WASM")
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::entities_load::EntitiesLoadEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntitiesLoadEvent(crate::pumpkin::plugin::event::EntitiesLoadEventData {
            chunk_x: self.chunk_x,
            chunk_z: self.chunk_z,
            entity_count: self.entity_ids.len() as u32,
            cancelled: false,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntitiesLoadEvent from WASM")
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::entities_unload::EntitiesUnloadEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::EntitiesUnloadEvent(crate::pumpkin::plugin::event::EntitiesUnloadEventData {
            chunk_x: self.chunk_x,
            chunk_z: self.chunk_z,
            entity_count: self.entity_ids.len() as u32,
            cancelled: false,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntitiesUnloadEvent from WASM")
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::world::generic_game::GenericGameEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::GenericGameEvent(crate::pumpkin::plugin::event::GenericGameEventData {
            event_id: self.event_key.clone(),
            pos: (self.position.x, self.position.y, self.position.z),
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::GenericGameEvent(_) => panic!("Cannot construct GenericGameEvent from WASM"),
            _ => panic!("unexpected event type"),
        }
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::GenericGameEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::loot_generate::LootGenerateEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::LootGenerateEvent(crate::pumpkin::plugin::event::LootGenerateEventData {
            loot_table: self.loot_table.clone(),
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::LootGenerateEvent(data) => Self {
                loot_table: data.loot_table,
                world: None,
                block_pos: None,
                entity_id: None,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::LootGenerateEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::portal_create::PortalCreateEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::PortalCreateEvent(crate::pumpkin::plugin::event::PortalCreateEventData {
            pos: to_wasm_block_position(self.block_pos),
            portal_type: format!("{:?}", self.portal_type),
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::PortalCreateEvent(_) => panic!("Cannot construct PortalCreateEvent from WASM"),
            _ => panic!("unexpected event type"),
        }
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PortalCreateEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::structure_grow::StructureGrowEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::StructureGrowEvent(crate::pumpkin::plugin::event::StructureGrowEventData {
            pos: to_wasm_block_position(self.block_pos),
            species: match self.species {
                TreeType::FancyOak => "Oak".to_string(),
                TreeType::MegaSpruce | TreeType::MegaPine => "Spruce".to_string(),
                TreeType::MegaJungle => "Jungle".to_string(),
                TreeType::PaleOak => "DarkOak".to_string(),
                TreeType::TallMangrove => "Mangrove".to_string(),
                species => format!("{species:?}"),
            },
            bone_meal: self.bone_meal,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::StructureGrowEvent(_) => panic!("Cannot construct StructureGrowEvent from WASM"),
            _ => panic!("unexpected event type"),
        }
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::StructureGrowEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::world::time_skip::TimeSkipEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::TimeSkipEvent(crate::pumpkin::plugin::event::TimeSkipEventData {
            skip_amount: self.skip_amount,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::TimeSkipEvent(data) => Self {
                skip_amount: data.skip_amount,
                world: None,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::TimeSkipEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::world::world_init::WorldInitEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Event::WorldInitEvent(crate::pumpkin::plugin::event::WorldInitEventData { target_world })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::WorldInitEvent(data) => Self {
                world: consume_world(state, &data.target_world),
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for pumpkin_core::plugin::api::events::world::world_save::WorldSaveEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::WorldSaveEvent(crate::pumpkin::plugin::event::WorldSaveEventData {
            world_name: self.world_name.clone(),
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::WorldSaveEvent(data) => Self {
                world_name: data.world_name,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::WorldSaveEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::world::lightning_strike::LightningStrikeEvent
{
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::LightningStrikeEvent(crate::pumpkin::plugin::event::LightningStrikeEventData {
            position: crate::events::to_wasm_position(self.position),
            is_effect: self.is_effect,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::LightningStrikeEvent(_) => {
                panic!("Cannot construct LightningStrikeEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::LightningStrikeEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }
}
