use crate::block::entities::{
    BlockEntity, block_entity_from_nbt, shulker_box::ShulkerBoxBlockEntity,
};
use crate::plugin::api::events::player::player_spawn_location::PlayerSpawnLocationEvent;
use crate::plugin::api::events::world::{
    chunk_load::ChunkLoad, chunk_unload::ChunkUnloadEvent, entities_load::EntitiesLoadEvent,
    entities_unload::EntitiesUnloadEvent,
};
use crossbeam::channel::Receiver;
use dashmap::DashMap;
use pumpkin_data::chunk::Biome;
use pumpkin_data::item::{BedrockItem, BedrockItemVersion};
use pumpkin_data::packet::CURRENT_MC_VERSION;
use pumpkin_data::poi_type::PoiType;
use pumpkin_protocol::bedrock::client::item_registry::{CItemRegistry, ItemData};
use pumpkin_protocol::bedrock::client::level_event::{CLevelEvent, LevelEvent};
use pumpkin_protocol::bedrock::client::{
    CBiomeDefinitionList, CJigsawStructureData, CVoxelShapes, block_actor_data::CBlockActorData,
};
use pumpkin_protocol::bedrock::network_item::NetworkItemDescriptor;
use pumpkin_protocol::codec::data_component::data_to_proto_sound;
use pumpkin_world::generation::generator::WorldGenerator;
use pumpkin_world::generation::proto_chunk::GenerationCache;
use pumpkin_world::poi::{PoiStorage, SectionPos};
use rayon::prelude::*;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, RwLock, Weak};
use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, Ordering},
};
use tracing::{debug, error, info, trace, warn};

mod active_chunks;
pub mod block_box;
mod drop_capture;
pub use crate::plugin::api::events::entity::creature_spawn::CreatureSpawnReason;
pub mod brightness;
pub mod chunker;
mod entity_index;
pub mod entity_log;
pub(crate) use entity_index::{EntityIndex, SectionRange};
use entity_log::EntityChange;
pub mod cat_spawner;
pub mod entity_islands;
pub mod explosion;
pub mod game_event;
mod gen_entities;
pub mod generation_cache;
pub mod growth;
pub mod loot;
pub mod map;
mod natural_change;
mod neighbor_updater;
pub mod patrol_spawner;
pub mod phantom_spawner;
mod plugin_data;
pub mod poi_scan;
pub mod portal;
pub mod raid;
pub mod random_sequences;
mod region_access;
mod region_tick;
pub mod spawn_finder;
pub mod stopwatches;
pub mod structure_events;
pub mod time;
pub mod update_suppression;
pub mod vibration;
pub mod village_siege;
pub mod wandering_trader_spawner;

use crate::block::RandomTickArgs;
use crate::world::chunker::is_within_chebyshev_distance;
use crate::{
    block::{
        BlockEvent, BlockEventQueue,
        entities::{ChunkBlockEntities, piston::PistonBlockEntity},
    },
    entity::item::ItemEntity,
};
use crate::{
    block::{
        registry::BlockRegistry,
        {OnNeighborUpdateArgs, OnScheduledTickArgs},
    },
    command::client_suggestions,
    entity::{
        Entity, EntityBase, RemovalReason,
        player::Player,
        r#type::{load_entity_from_nbt, load_static_entity_from_nbt, self_and_passengers},
    },
    error::PumpkinError,
    net::{ClientPlatform, bedrock::BedrockClient, java::JavaClient},
    plugin::{
        block::block_break::BlockBreakEvent,
        player::{
            player_change_world::PlayerChangeWorldEvent, player_join::PlayerJoinEvent,
            player_leave::PlayerLeaveEvent, player_respawn::PlayerRespawnEvent,
        },
    },
    server::{Server, scheduler::ScheduledFunctionQueue},
};
use active_chunks::{ActiveChunkTracker, ActivePlayerArea};
use arc_swap::ArcSwap;
use border::Worldborder;
use bytes::BufMut;
pub use explosion::{
    BlockInteraction, DefaultExplosionDamageCalculator, Explosion, ExplosionDamageCalculator,
    ExplosionInteraction, SimpleExplosionDamageCalculator,
};
use pumpkin_config::BasicConfiguration;
use pumpkin_data::block_properties::{blocks_movement, is_air};
use pumpkin_data::block_rotation::{Mirror, Rotation};
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::dimension::Dimension;
use pumpkin_data::entity::MobCategory;
use pumpkin_data::fluid::FluidState;
use pumpkin_data::game_rules::{GameRule, GameRuleValue};
use pumpkin_data::noise_settings::NoiseSettings;
use pumpkin_data::{
    Block, BlockStateId,
    entity::{EntityStatus, EntityType},
    fluid::Fluid,
    item_stack::ItemStack,
    particle::Particle,
    sound::{Sound, SoundCategory},
    world::{RAW, WorldEvent},
};
use pumpkin_data::{BlockDirection, BlockState, HorizontalFacingExt, translation};
use pumpkin_inventory::Inventory;
use pumpkin_inventory::screen_handler::InventoryPlayer;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::bedrock::client::set_actor_data::{CSetActorData, PropertySyncData};
use pumpkin_protocol::bedrock::client::start_game::{CStartGame, ServerTelemetryData};
use pumpkin_protocol::java::client::play::{
    CBlockUpdate, CDisguisedChatMessage, CExplosion, CRespawn, CSetBlockDestroyStage, CWorldEvent,
    PlayerSpawnData,
};
use pumpkin_protocol::java::client::play::{CPlayerSpawnPosition, CSystemChatMessage};
use pumpkin_protocol::java::client::play::{CSetEntityMetadata, Metadata};
use pumpkin_protocol::{
    BClientPacket, ClientPacket, IdOr, SoundEvent,
    bedrock::{
        client::{
            block_event::CBlockEvent as CBedrockBlockEvent,
            common::BuildPlatform,
            creative_content::{
                CCreativeContent, CreativeCategory, CreativeGroupInfoPayload,
                CreativeItemEntryPayload,
            },
            level_sound_event::CLevelSoundEvent,
            player_list::{CPlayerList, PlayerListEntry, Skin},
            remove_actor::CRemoveActor,
            start_game::{Experiments, GamePublishSetting, LevelSettings},
            update_attributes::{AttributeData, CUpdateAttributes},
        },
        server::{
            actor_event::{ActorEventID, SActorEvent},
            text::SText,
        },
    },
    codec::{var_int::VarInt, var_long::VarLong, var_uint::VarUInt, var_ulong::VarULong},
    java::{
        self,
        client::play::{
            CBlockEntityData, CDamageEvent, CEntityStatus, CGameEvent, CLogin, CMultiBlockUpdate,
            CPlayerInfoUpdate, CRemoveEntities, CRemovePlayerInfo, CSetSelectedSlot, CSoundEffect,
            GameEvent, InitChat, PlayerAction, PlayerInfoFlags,
        },
        server::play::SChatMessage,
    },
};
use pumpkin_protocol::{
    codec::item_stack_seralizer::ItemStackSerializer,
    java::client::play::{
        CBlockEvent, CParticle, CRemoveMobEffect, CSetEquipment, CUpdateMobEffect,
    },
};
use pumpkin_util::resource_location::ResourceLocation;
use pumpkin_util::text::{TextComponent, color::NamedColor};
use pumpkin_util::version::JavaMinecraftVersion;
use pumpkin_util::{
    Difficulty,
    math::{boundingbox::BoundingBox, position::BlockPos, vector3::Vector3},
};
use pumpkin_util::{
    math::{position::chunk_section_from_pos, vector2::Vector2},
    random::{RandomImpl, get_seed, xoroshiro128::Xoroshiro},
};
use pumpkin_world::world::{GetBlockError, WorldPortalExt};
use pumpkin_world::world_info::{
    DimensionSpawn, MAXIMUM_SUPPORTED_WORLD_DATA_VERSION,
    data_files::{DimensionClock, load_saved_data, minecraft_data_dir, update_saved_data},
};
use pumpkin_world::{
    CURRENT_BEDROCK_MC_VERSION, biome,
    chunk::{io::Dirtiable, palette::bedrock_water_state},
};
use pumpkin_world::{chunk::ChunkData, chunk_system::ChunkPos, world::BlockAccessor};
use pumpkin_world::{
    level::{Level, SyncEntityChunk},
    tick::{TickPriority, order},
};
pub use pumpkin_world::{world::BlockFlags, world_info::LevelData};
use rand::seq::{IndexedRandom, SliceRandom};
use rand::{RngExt, rng};
use scoreboard::Scoreboard;
use time::LevelTime;

pub mod block_placer;
pub mod border;
pub mod bossbar;
pub mod custom_bossbar;
pub mod dragon_fight;
pub mod end_podium;
pub mod entity_tracker;
pub mod environment;
#[cfg(test)]
mod compact_tests;
#[cfg(test)]
mod golden_tests;
pub mod natural_spawner;
#[cfg(test)]
mod player_section_order_tests;
mod player_touch;
#[cfg(test)]
mod sweep_parity_tests;
#[cfg(test)]
mod tnt_bench;
pub(crate) use player_touch::pickup_area;
mod saved_data;
pub mod scoreboard;
mod tick_regions;
pub mod tick_scope;
use tick_scope::{TickScope, TurnPhase};
pub mod waypoints;
pub mod weather;

pub use environment::EnvironmentAttributes;
pub use pumpkin_data::environment_attribute::{Activity, MoonPhase};

use crate::plugin::api::events::{Cancellable, Payload, world::generic_game::GenericGameEvent};
use crate::world::natural_spawner::{SpawnState, spawn_for_chunk};
use crate::world::player_touch::{pickup_body, touch_entities};
use pumpkin_config::lighting::LightingEngineConfig;
use pumpkin_data::effect::StatusEffect;
use pumpkin_world::chunk::ChunkHeightmapType::{self, MotionBlocking, WorldSurface};
use uuid::Uuid;
use weather::Weather;

pub(crate) const MAX_LIGHT_LEVEL: u8 = 15;
pub(crate) const POI_TYPE_TEST_INSTANCE: &str = "minecraft:test_instance";
const LIGHTNING_ROD_SEARCH_RADIUS: i32 = 128;
/// How far a world event reaches, in blocks.
const WORLD_EVENT_RANGE: f64 = 64.0;
/// How far from a player a global world event is placed at most, in blocks.
const GLOBAL_EVENT_DISTANCE: f64 = 32.0;
/// The longest entity list `tick_filter_chunk_memo` walks on one thread; longer lists are
/// filtered in parallel as without it.
const TICK_FILTER_MEMO_MAX: usize = 8192;
pub const MOON_BRIGHTNESS_PER_PHASE: [f32; 8] = [1.0, 0.75, 0.5, 0.25, 0.0, 0.25, 0.5, 0.75];

fn bedrock_chest_block_actor(state_id: BlockStateId, position: BlockPos) -> Option<NbtCompound> {
    crate::block::entities::chest_like_block_entity::build_chest_actor(position, state_id, None)
}

fn world_border_file(level: &Level) -> PathBuf {
    minecraft_data_dir(&level.level_folder.dim_folder).join("world_border.dat")
}

fn scheduled_functions_file(level: &Level) -> PathBuf {
    minecraft_data_dir(&level.level_folder.dim_folder).join(ScheduledFunctionQueue::FILE)
}

fn dragon_fight_file(level: &Level) -> PathBuf {
    minecraft_data_dir(&level.level_folder.dim_folder).join("ender_dragon_fight.dat")
}

/// The saved fight, and whether a save may replace its file.
fn load_dragon_fight(
    level: &Level,
) -> (
    pumpkin_inventory::packet_lock::LeafMutex<dragon_fight::DragonFight>,
    bool,
) {
    let mut fight = dragon_fight::DragonFight::new();
    let data = load_saved_data(&dragon_fight_file(level));
    match &data {
        Ok(data) => fight.read_nbt(data),
        Err(error) => error!("Failed to load the dragon fight: {error}"),
    }
    fight.init(level.seed.0, BlockPos::ZERO);
    (
        pumpkin_inventory::packet_lock::LeafMutex::new(fight),
        data.is_ok(),
    )
}

/// The uuid by which plugins know a world, in the file of Paper's `PaperWorldMetadata`.
fn load_world_uuid(level: &Level, server: &Weak<Server>) -> Uuid {
    const UUID: &str = "uuid";
    let data_dir = level.level_folder.dim_folder.join("data");
    let path = data_dir.join("paper").join("metadata.dat");
    let saved = match load_saved_data(&path) {
        Ok(data) => data.get_uuid(UUID),
        Err(error) => {
            // The file is still there, so the world has its uuid again after a restart.
            error!("Failed to load the world uuid: {error}");
            return Uuid::new_v4();
        }
    };
    // A copied world folder has the uuid of the original, but worlds are compared by uuid.
    let is_taken = |uuid: Uuid| {
        server
            .upgrade()
            .is_some_and(|server| server.worlds.load().iter().any(|world| world.uuid == uuid))
    };
    if let Some(uuid) = saved
        && !is_taken(uuid)
    {
        return uuid;
    }

    let uuid = Uuid::new_v4();
    let version = MAXIMUM_SUPPORTED_WORLD_DATA_VERSION;
    if let Err(error) = update_saved_data(&path, version, |data| data.put_uuid(UUID, uuid)) {
        error!("Failed to save the world uuid: {error}");
    }
    uuid
}

/// Test-only phase timer of `World::tick_in`, read by the Lithium-step profile.
#[cfg(test)]
pub(crate) mod probe {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    type Totals = Vec<(&'static str, f64)>;

    static STATE: Mutex<(Option<Instant>, Totals)> = Mutex::new((None, Vec::new()));

    /// The runtime names of [`span_named`], each leaked once.
    static NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

    /// Off by default: only the `lith_profile` bench turns the probes on, so every
    /// other test pays one relaxed load per probe and never takes the global lock.
    static ENABLED: AtomicBool = AtomicBool::new(false);

    /// Turns the probes on or off and returns the previous value.
    pub fn set_enabled(on: bool) -> bool {
        ENABLED.swap(on, Ordering::Relaxed)
    }

    fn enabled() -> bool {
        ENABLED.load(Ordering::Relaxed)
    }

    /// Adds the time since the previous mark to `name`; `""` only restarts the clock.
    pub fn mark(name: &'static str) {
        if !enabled() {
            return;
        }
        let now = Instant::now();
        let mut state = STATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(last) = state.0
            && !name.is_empty()
        {
            let ms = now.duration_since(last).as_secs_f64() * 1000.0;
            match state.1.iter_mut().find(|(n, _)| *n == name) {
                Some(entry) => entry.1 += ms,
                None => state.1.push((name, ms)),
            }
        }
        state.0 = Some(now);
    }

    /// Held by tests that flip the process-wide `pumpkin_util::lith` switches.
    pub static LITH_SWITCHES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Spans can be turned off on their own (marks stay): many spans from parallel entity
    /// ticks contend on the probe lock and distort the wall times of the phases.
    static SPANS: AtomicBool = AtomicBool::new(true);

    /// Turns the spans on or off and returns the previous value.
    pub fn set_spans(on: bool) -> bool {
        SPANS.swap(on, Ordering::Relaxed)
    }

    /// Times the scope of the returned guard under `name`.
    pub fn span(name: &'static str) -> Span {
        if !enabled() || !SPANS.load(Ordering::Relaxed) {
            return Span(None);
        }
        Span(Some((name, Instant::now())))
    }

    /// [`span`] under a runtime name, built only while the probes are on and interned once.
    pub fn span_named(name: impl FnOnce() -> String) -> Span {
        if !enabled() {
            return Span(None);
        }
        let name = name();
        let mut names = NAMES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let found = names.iter().find(|n| **n == name).copied();
        let name = found.unwrap_or_else(|| {
            let leaked: &'static str = Box::leak(name.into_boxed_str());
            names.push(leaked);
            leaked
        });
        drop(names);
        span(name)
    }

    pub struct Span(Option<(&'static str, Instant)>);

    impl Drop for Span {
        fn drop(&mut self) {
            let Some((name, start)) = self.0 else {
                return;
            };
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            let mut state = STATE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match state.1.iter_mut().find(|(n, _)| *n == name) {
                Some(entry) => entry.1 += ms,
                None => state.1.push((name, ms)),
            }
        }
    }

    /// Island plans are compared with their optimisations flipped (`island_*` switches): in
    /// test builds every plan is made a second time with [`PlanOptions::flipped`] and must give
    /// the same islands in the same order. The options are handed down, so the process-wide
    /// switches never change and plans of other regions and worlds are not disturbed. Benches
    /// turn it off (it doubles the planning).
    ///
    /// [`PlanOptions::flipped`]: crate::world::entity_islands::PlanOptions::flipped
    static CHECK_PLANS: AtomicBool = AtomicBool::new(true);
    /// Plans compared so far, by world (`Some` plans only).
    static CHECKED_PLANS: std::sync::Mutex<Option<rustc_hash::FxHashMap<usize, usize>>> =
        std::sync::Mutex::new(None);

    /// Turns the plan comparison on or off and returns the previous value.
    pub fn set_check_plans(on: bool) -> bool {
        CHECK_PLANS.swap(on, Ordering::Relaxed)
    }

    /// How many plans of `world` were compared.
    pub fn checked_plans(world: &crate::world::World) -> usize {
        CHECKED_PLANS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(|counts| counts.get(&(std::ptr::from_ref(world) as usize)).copied())
            .unwrap_or(0)
    }

    /// Compares `islands` of `world` with the plan `again` makes with the options flipped;
    /// `again` gives `None` when the plans cannot be compared (a chain borrowed the region in
    /// between and may have changed what the plans read).
    pub fn check_plan(
        world: &crate::world::World,
        islands: Option<&Vec<Vec<usize>>>,
        again: impl FnOnce() -> Option<Option<Vec<Vec<usize>>>>,
    ) {
        if !CHECK_PLANS.load(Ordering::Relaxed) {
            return;
        }
        let Some(other) = again() else {
            return;
        };
        assert_eq!(
            islands,
            other.as_ref(),
            "island plans differ with the island optimisations flipped"
        );
        if islands.is_some() {
            *CHECKED_PLANS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_or_insert_with(Default::default)
                .entry(std::ptr::from_ref(world) as usize)
                .or_insert(0) += 1;
        }
    }

    /// The summed phases since the last take.
    pub fn take() -> Vec<(&'static str, f64)> {
        let mut state = STATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.0 = None;
        std::mem::take(&mut state.1)
    }
}

fn tick_entity(entity: &dyn EntityBase, server: &Server) {
    let base = entity.get_entity();
    base.tick_count.fetch_add(1, Relaxed);
    // Vanilla `rideTick`: a rider starts its tick without motion.
    if base.has_vehicle() {
        base.velocity.store(Vector3::default());
    }
    // The world the entity ticks in, even if it changes dimension during the tick.
    let world = base.world.load_full();
    #[cfg(test)]
    let _probe = probe::span(base.entity_type.resource_name);
    entity.tick(entity, server);
    // A hopper minecart changed a container: comparators hear it now.
    world.flush_output_signal_queue();
}

fn tick_passengers(vehicle: &dyn EntityBase, ticking: &FxHashSet<i32>, server: &Server) {
    let base = vehicle.get_entity();
    let passengers = base
        .passengers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    for passenger in passengers {
        let rider = passenger.get_entity();
        if rider.is_removed()
            || rider
                .get_vehicle()
                .is_none_or(|current| current.get_entity().entity_id != base.entity_id)
        {
            continue;
        }
        if passenger.get_player().is_some() {
            // Players already ran their gameplay tick in the player phase.
            crate::entity::position_rider(vehicle, passenger.as_ref());
        } else {
            let active = ticking.contains(&rider.entity_id);
            if active {
                tick_entity(passenger.as_ref(), server);
                if rider.is_removed() {
                    continue;
                }
            }
            crate::entity::ride_tick(passenger.as_ref());
            if !active {
                // Keep positioning inactive riders without ticking their subtree.
                crate::entity::ride_tick_riders(passenger.as_ref());
                continue;
            }
        }
        tick_passengers(passenger.as_ref(), ticking, server);
    }
}

use rustc_hash::{FxHashMap, FxHashSet};

impl PumpkinError for GetBlockError {
    fn is_kick(&self) -> bool {
        false
    }

    fn severity(&self) -> tracing::Level {
        tracing::Level::WARN
    }

    fn client_kick_reason(&self) -> Option<String> {
        None
    }
}

/// The id of the next loaded world.
static NEXT_WORLD_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// What a break left to do once the player used the tool.
pub(crate) struct BrokenBlock {
    pub state_id: BlockStateId,
    /// Whether plugins let it drop items.
    drop_items: bool,
    exp: u32,
    /// The block and its block entity, if a plugin wants to see the items.
    before: Option<(BlockStateId, Option<NbtCompound>)>,
    capture: Option<drop_capture::DropCapture>,
}

/// Represents a Minecraft world, containing entities, players, and the underlying level data.
///
/// Each dimension (Overworld, Nether, End) typically has its own `World`.
///
/// **Key Responsibilities:**
///
/// - Manages the `Level` instance for handling chunk-related operations.
/// - Stores and tracks active `Player` entities within the world.
/// - Provides a central hub for interacting with the world's entities and environment.
#[repr(C)]
pub struct World {
    /// Represents the World's Unique Identifier
    pub uuid: Uuid,
    /// The underlying level, responsible for chunk management and terrain generation.
    pub level: Arc<Level>,
    pub level_info: Arc<ArcSwap<LevelData>>,
    /// A map of active players within the world, keyed by their unique UUID.
    pub players: ArcSwap<Vec<Arc<Player>>>,
    /// A map of active entities within the world, keyed by their unique UUID.
    /// This does not include players.
    pub entities: ArcSwap<Vec<Arc<dyn EntityBase>>>,
    pub(crate) entity_index: Arc<EntityIndex>,
    /// Entities a plugin event is about while they are not in the world yet.
    unplaced_entities: DashMap<i32, Arc<dyn EntityBase>>,
    island_schedule: std::sync::Mutex<entity_islands::Schedule>,
    /// The server's scoreboard. Every world shares it, as vanilla's `ServerLevel.getScoreboard`
    /// returns the server's.
    pub scoreboard: Arc<pumpkin_inventory::packet_lock::PacketMutex<Scoreboard>>,
    /// The world's worldborder, defining the playable area and controlling its expansion or contraction.
    pub worldborder: pumpkin_inventory::packet_lock::PacketMutex<Worldborder>,
    /// Not if its file is there but could not be read, so that a save does not replace it.
    can_save_worldborder: bool,
    pub scheduled_functions: ScheduledFunctionQueue,
    can_save_scheduled_functions: bool,
    can_save_dragon_fight: bool,
    /// Unique in this process, unlike the address of a world, which a later one can reuse.
    /// Taken from [`NEXT_WORLD_ID`].
    pub(crate) instance_id: u64,
    /// The world's time, including counting ticks for weather, time cycles, and statistics.
    pub level_time: std::sync::Mutex<LevelTime>,
    /// The type of dimension the world is in.
    pub dimension: Dimension,
    pub sea_level: i32,
    pub min_y: i32,
    /// The world's weather, including rain and thunder levels.
    pub weather: std::sync::Mutex<Weather>,
    /// Block Behaviour
    pub block_registry: Arc<BlockRegistry>,
    pub server: Weak<Server>,
    synced_block_event_queue: std::sync::Mutex<BlockEventQueue>,
    /// Vanilla `ServerLevel.handlingTick`: true from the time advance to the block events.
    handling_tick: AtomicBool,
    /// A map of unsent block changes, keyed by block position.
    unsent_block_changes: std::sync::Mutex<HashMap<BlockPos, BlockStateId>>,
    /// Persisted vanilla POI storage for portals, test controllers, and other block POIs.
    pub portal_poi: std::sync::Mutex<portal::PortalPoiStorage>,
    poi_chunk_receiver: std::sync::Mutex<Receiver<(ChunkPos, Weak<ChunkData>)>>,
    /// Villager job sites and their current owners.
    pub wandering_trader_spawner: wandering_trader_spawner::WanderingTraderSpawner,
    pub phantom_spawner: phantom_spawner::PhantomSpawner,
    pub cat_spawner: cat_spawner::CatSpawner,
    pub patrol_spawner: patrol_spawner::PatrolSpawner,
    pub waypoints: waypoints::WaypointManager,
    pub village_siege: village_siege::VillageSiege,
    /// Active raids in this world.
    pub raids: pumpkin_inventory::packet_lock::PacketMutex<raid::Raids>,
    /// End Dragon fight manager (only present in `THE_END` dimension).
    pub dragon_fight: Option<pumpkin_inventory::packet_lock::LeafMutex<dragon_fight::DragonFight>>,
    /// Vanilla `ServerLevel.dragonParts`: the parts of the ender dragons by entity id, in the
    /// iteration order of its `Int2ObjectOpenHashMap`.
    dragon_parts: std::sync::Mutex<DragonParts>,
    /// [`Self::dragon_parts`] in map order, read without the lock (empty outside dragon fights).
    dragon_parts_view: ArcSwap<Vec<DragonPartEntry>>,
    pub spawn_state: ArcSwap<SpawnState>,
    natural_spawn_chunk_cache: std::sync::Mutex<NaturalSpawnChunkCache>,
    pub active_chunks: RwLock<Arc<FxHashSet<Vector2<i32>>>>,
    pub(crate) navigation_change_sequence: std::sync::atomic::AtomicU64,
    /// Entities spawned by ticking entities, with their sequential order.
    tick_spawns: std::sync::Mutex<Vec<(u64, i32)>>,
    active_chunk_tracker: std::sync::Mutex<ActiveChunkTracker>,
    pending_forced_entity_chunks: std::sync::Mutex<FxHashSet<Vector2<i32>>>,
    /// Region mode: entities chunk generation made, waiting for their chunk's owner (K3).
    generated_entities: gen_entities::GenEntityInbox,
    pub forced_chunks: std::sync::Mutex<FxHashSet<Vector2<i32>>>,
    /// `GameTest` force leases, separate from persistent `/forceload` chunks.
    pub(crate) game_test_forced_chunks: std::sync::Mutex<FxHashMap<Vector2<i32>, usize>>,
    /// Vanilla `TicketType.PORTAL`.
    pub portal_tickets: portal::ticket::PortalTickets,
    /// The chunks portal tickets make block ticking but not entity ticking, as of the last
    /// active-chunk update of the whole world ([`Self::portal_block_ticking_in`]).
    portal_block_ticking: ArcSwap<FxHashSet<Vector2<i32>>>,
    /// The same per region, taken once at the start of each region's tick with its active
    /// chunks and only of the chunks it owns: every phase of one region tick sees the same
    /// set, and no other region's refresh replaces it in between.
    portal_block_ticking_regions:
        DashMap<crate::server::regions::regionizer::RegionId, Arc<FxHashSet<Vector2<i32>>>>,
    /// Block entities indexed by chunk, so ticking only visits the currently
    /// active chunks instead of scanning every loaded block entity each tick.
    pub block_entities: DashMap<Vector2<i32>, ChunkBlockEntities>,
    /// Whether a plugin listens to the hopper events (then no hopper sleeps,
    /// `pumpkin_util::lith::HOPPER_SLEEPING`), as `generation * 2 + heard` for the
    /// `plugin::handler_generation` it was read at; `u64::MAX` before the first read.
    hopper_listeners: std::sync::atomic::AtomicU64,
    /// Moves on when a region of this world merges or splits: its sleeping block entities look
    /// again (`pumpkin_util::lith::HOPPER_SLEEPING`, `BLOCK_ENTITY_SLEEPING`).
    sleep_epoch: std::sync::atomic::AtomicU32,
    pending_block_entity_migrations: crossbeam::queue::SegQueue<Vector2<i32>>,
    /// Chunks that may have become complete, blocks and entities, since the last tick.
    loaded_chunks_to_announce: crossbeam::queue::SegQueue<Vector2<i32>>,
    /// Chunks that plugins know as loaded.
    announced_chunks: std::sync::Mutex<FxHashSet<Vector2<i32>>>,
    /// Persistent custom data for the world (matching Bukkit's `PersistentDataHolder`)
    pub custom_data: std::sync::Mutex<NbtCompound>,
    /// Persistent custom data for block entities at specific positions
    pub custom_block_entity_data: DashMap<BlockPos, NbtCompound>,
    /// Like [`Entity::unread_tags`], for loaded block entities.
    unread_block_entity_tags: DashMap<BlockPos, NbtCompound>,
    /// The block entities on a wrong block that the log named ([`Self::block_entity_fits`]).
    misplaced_block_entities: std::sync::Mutex<rustc_hash::FxHashSet<BlockPos>>,
    plugin_data: plugin_data::PluginData,
    pub entity_log: entity_log::EntityLog,
    pub(crate) encoded_chunk_cache: DashMap<Vector2<i32>, crate::net::chunk_sender::EncodedChunk>,
    /// Entity tracker responsible for tracking entity visibility and sending delta/status packets to watchers.
    pub entity_tracker: entity_tracker::EntityTracker,
    /// Vanilla `max-chained-neighbor-updates` of this level (negative: no limit), read when a
    /// neighbour-update chain starts.
    max_chained_neighbor_updates: std::sync::atomic::AtomicI32,
    /// The region side of the world while it runs in region scope (S6); never set in `global`.
    regions: std::sync::OnceLock<Arc<crate::server::regions::region::WorldRegions>>,
    /// Orders block-entity stamp conversions against merges (S10 review fix): a save or a load
    /// converts with the chunk owner's lag under the read side, a merge changes owners, clocks
    /// and block-entity stamps under the write side ([`Self::clock_epoch_read`]). Only taken in
    /// region scope.
    pub(crate) clock_epoch: std::sync::RwLock<()>,
    /// Block entities read from their chunk's save while no region owned the chunk (S12, the
    /// S10 deferred item): their stamps are still world-clock values. When the router gives the
    /// chunk an owner, they move onto its clock ([`Self::adopt_unowned_block_entities`]).
    /// Only filled in region scope.
    unowned_block_entities: std::sync::Mutex<UnownedBlockEntities>,
    /// Region-mode unload (S12): the world's entities were saved by its unload cut; no entity
    /// changes into it any more ([`Self::retire_entities`]).
    retired: AtomicBool,
    /// Sensor broad-phase snapshots are invalid after exceptional position changes.
    pub(crate) sensor_position_epoch: std::sync::atomic::AtomicU64,
}

#[derive(Clone, Copy)]
pub(crate) enum BlockBreakingProgress {
    Start { stage: i32, speed: f32 },
    Update { stage: i32, speed: Option<f32> },
    Stop,
}

impl PartialEq for World {
    fn eq(&self, other: &Self) -> bool {
        self.uuid == other.uuid
    }
}

impl Eq for World {}

/// Storage blocks that do nothing on their own: without a visitor they need no tick and show
/// clients no data.
fn is_storage_block_entity(nbt: &NbtCompound) -> bool {
    nbt.get_string("id").is_some_and(|id| {
        matches!(
            id.strip_prefix("minecraft:").unwrap_or(id),
            "chest" | "trapped_chest" | "barrel" | "shulker_box" | "dispenser" | "dropper"
        )
    })
}

impl World {
    const TAB_LIST_ADD_FLAGS: u8 = PlayerInfoFlags::ADD_PLAYER.bits()
        | PlayerInfoFlags::UPDATE_LISTED.bits()
        | PlayerInfoFlags::UPDATE_GAME_MODE.bits()
        | PlayerInfoFlags::UPDATE_LATENCY.bits()
        | PlayerInfoFlags::UPDATE_LIST_PRIORITY.bits()
        | PlayerInfoFlags::UPDATE_HAT.bits();

    #[must_use]
    pub fn is_flat(&self) -> bool {
        // Vanilla ServerLevel.isFlat uses the Overworld generator for every dimension.
        let overworld_id = Dimension::OVERWORLD.minecraft_name;
        if let Some(server) = self.server.upgrade()
            && let Some(overworld) = server
                .worlds
                .load()
                .iter()
                .find(|world| world.dimension.minecraft_name == overworld_id)
        {
            return matches!(
                overworld.level.world_gen().as_ref(),
                WorldGenerator::Flat(_)
            );
        }
        if self.dimension.minecraft_name == overworld_id {
            return matches!(self.level.world_gen().as_ref(), WorldGenerator::Flat(_));
        }
        self.level_info
            .load()
            .world_gen_settings
            .dimensions
            .get(overworld_id)
            .is_some_and(|dimension| dimension.generator.generator_type == "minecraft:flat")
    }

    pub async fn get_block_state_id_async(&self, position: &BlockPos) -> BlockStateId {
        if !self.is_in_build_limit(*position) {
            return Block::AIR.default_state.id;
        }

        let (chunk_coordinate, relative) = position.chunk_and_chunk_relative_position();
        self.level
            .get_or_fetch_chunk(chunk_coordinate, |chunk| {
                chunk
                    .section
                    .get_block_absolute_y(relative.x as usize, relative.y, relative.z as usize)
                    .unwrap_or(Block::AIR.default_state.id)
            })
            .await
    }

    pub async fn get_block_state_async(&self, position: &BlockPos) -> &'static BlockState {
        let id = self.get_block_state_id_async(position).await;
        BlockState::from_id(id)
    }

    pub async fn get_heightmap_height_async(
        &self,
        height_map: ChunkHeightmapType,
        x: i32,
        z: i32,
    ) -> i32 {
        let chunk_pos = Vector2::new(x >> 4, z >> 4);
        self.level
            .get_or_fetch_chunk(chunk_pos, |chunk| {
                chunk
                    .heightmap
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(height_map, x, z, self.min_y)
            })
            .await
    }

    #[must_use]
    #[expect(clippy::too_many_lines)]
    pub fn load(
        level: Arc<Level>,
        level_info: Arc<ArcSwap<LevelData>>,
        dimension: Dimension,
        block_registry: Arc<BlockRegistry>,
        server: Weak<Server>,
    ) -> Self {
        // TODO
        let generation_settings = NoiseSettings::from_dimension(&dimension);

        // POI regions are loaded from disk when queried.
        let portal_poi = portal::PortalPoiStorage::new(level.level_folder.poi_folder.clone());
        let poi_chunk_receiver = level.chunk_listener.add_global_chunk_listener();
        let (dragon_fight, can_save_dragon_fight) = (dimension.minecraft_name
            == Dimension::THE_END.minecraft_name)
            .then(|| load_dragon_fight(&level))
            .unzip();

        let plugin_data = plugin_data::PluginData::load(&level);
        let custom_data_path = level
            .level_folder
            .root_folder
            .join("pumpkin_custom_data.nbt");
        let custom_data = if custom_data_path.exists()
            && let Ok(bytes) = std::fs::read(&custom_data_path)
            && let Ok(nbt) = pumpkin_nbt::Nbt::read_unnamed(
                &mut pumpkin_nbt::deserializer::NbtReadHelperJava::new(&mut std::io::Cursor::new(
                    bytes,
                )),
            ) {
            nbt.root_tag
        } else {
            NbtCompound::new()
        };

        if let Some(server_arc) = server.upgrade() {
            let _ = level.rt_handle.set(server_arc.runtime.clone());
        }

        let forced_chunks: FxHashSet<_> =
            pumpkin_world::world_info::data_files::read_forced_chunks(
                &level.level_folder.dim_folder,
            )
            .into_iter()
            .collect();
        let mut chunk_loading = level
            .chunk_loading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for &pos in &forced_chunks {
            chunk_loading.add_force_ticket(pos);
        }
        chunk_loading.send_change();
        drop(chunk_loading);

        let mut worldborder =
            Worldborder::from_level_info(&level_info.load(), dimension.coordinate_scale);
        let saved_worldborder = load_saved_data(&world_border_file(&level));
        match &saved_worldborder {
            Ok(data) => worldborder.read_nbt(data),
            Err(error) => error!("Failed to load the world border: {error}"),
        }
        let saved_functions = load_saved_data(&scheduled_functions_file(&level));
        if let Err(error) = &saved_functions {
            error!("Failed to load the scheduled functions: {error}");
        }

        let max_chained_neighbor_updates = server.upgrade().map_or(
            neighbor_updater::DEFAULT_MAX_CHAINED_NEIGHBOR_UPDATES,
            |server| server.basic_config.max_chained_neighbor_updates,
        );
        Self {
            uuid: load_world_uuid(&level, &server),
            level,
            level_info,
            players: ArcSwap::new(Arc::new(Vec::new())),
            entities: ArcSwap::new(Arc::new(Vec::new())),
            entity_index: Arc::default(),
            unplaced_entities: DashMap::new(),
            island_schedule: std::sync::Mutex::default(),
            // A world without a server, as in unit tests, has one of its own.
            scoreboard: server
                .upgrade()
                .map(|server| server.scoreboard.clone())
                .unwrap_or_default(),
            worldborder: pumpkin_inventory::packet_lock::PacketMutex::new(worldborder),
            can_save_worldborder: saved_worldborder.is_ok(),
            can_save_scheduled_functions: saved_functions.is_ok(),
            scheduled_functions: saved_functions
                .as_ref()
                .map(ScheduledFunctionQueue::from_nbt)
                .unwrap_or_default(),
            can_save_dragon_fight: can_save_dragon_fight.unwrap_or(false),
            instance_id: NEXT_WORLD_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            level_time: std::sync::Mutex::new(LevelTime::new()),
            dimension,
            weather: std::sync::Mutex::new(Weather::new()),
            block_registry,
            sea_level: generation_settings.sea_level,
            min_y: i32::from(generation_settings.shape.min_y),
            synced_block_event_queue: std::sync::Mutex::new(BlockEventQueue::default()),
            handling_tick: AtomicBool::new(false),
            unsent_block_changes: std::sync::Mutex::new(HashMap::new()),
            portal_poi: std::sync::Mutex::new(portal_poi),
            poi_chunk_receiver: std::sync::Mutex::new(poi_chunk_receiver),
            wandering_trader_spawner: wandering_trader_spawner::WanderingTraderSpawner::default(),
            phantom_spawner: phantom_spawner::PhantomSpawner::default(),
            cat_spawner: cat_spawner::CatSpawner::default(),
            patrol_spawner: patrol_spawner::PatrolSpawner::default(),
            waypoints: waypoints::WaypointManager::default(),
            village_siege: village_siege::VillageSiege::default(),
            raids: pumpkin_inventory::packet_lock::PacketMutex::new(raid::Raids::default()),
            dragon_fight,
            dragon_parts: std::sync::Mutex::new(DragonParts::default()),
            dragon_parts_view: ArcSwap::new(Arc::default()),
            spawn_state: ArcSwap::new(Arc::new(SpawnState::empty())),
            natural_spawn_chunk_cache: std::sync::Mutex::new(NaturalSpawnChunkCache::default()),
            active_chunks: RwLock::new(Arc::default()),
            navigation_change_sequence: std::sync::atomic::AtomicU64::new(0),
            tick_spawns: std::sync::Mutex::new(Vec::new()),
            active_chunk_tracker: std::sync::Mutex::new(ActiveChunkTracker::default()),
            pending_forced_entity_chunks: std::sync::Mutex::new(FxHashSet::default()),
            generated_entities: gen_entities::GenEntityInbox::default(),
            forced_chunks: std::sync::Mutex::new(forced_chunks),
            game_test_forced_chunks: std::sync::Mutex::new(FxHashMap::default()),
            portal_tickets: portal::ticket::PortalTickets::default(),
            portal_block_ticking: ArcSwap::default(),
            portal_block_ticking_regions: DashMap::new(),
            server,
            block_entities: DashMap::new(),
            hopper_listeners: std::sync::atomic::AtomicU64::new(u64::MAX),
            sleep_epoch: std::sync::atomic::AtomicU32::new(0),
            pending_block_entity_migrations: crossbeam::queue::SegQueue::new(),
            loaded_chunks_to_announce: crossbeam::queue::SegQueue::new(),
            announced_chunks: std::sync::Mutex::new(FxHashSet::default()),
            custom_data: std::sync::Mutex::new(custom_data),
            custom_block_entity_data: DashMap::new(),
            unread_block_entity_tags: DashMap::new(),
            misplaced_block_entities: std::sync::Mutex::default(),
            plugin_data,
            entity_log: entity_log::EntityLog::default(),
            encoded_chunk_cache: DashMap::new(),
            entity_tracker: entity_tracker::EntityTracker::new(),
            max_chained_neighbor_updates: std::sync::atomic::AtomicI32::new(
                max_chained_neighbor_updates,
            ),
            regions: std::sync::OnceLock::new(),
            clock_epoch: std::sync::RwLock::new(()),
            unowned_block_entities: std::sync::Mutex::default(),
            retired: AtomicBool::new(false),
            sensor_position_epoch: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// The chunks of `scope` outside `active` whose blocks tick because of a portal ticket:
    /// vanilla's block-ticking ring of the ticket, where scheduled block and fluid ticks, block
    /// events and block entities run, but no entities, random ticks or weather.
    pub(crate) fn portal_block_ticking_in(
        &self,
        scope: &TickScope<'_>,
        active: &FxHashSet<Vector2<i32>>,
    ) -> FxHashSet<Vector2<i32>> {
        let ring = self.portal_block_ticking_of(scope);
        if ring.is_empty() {
            return FxHashSet::default();
        }
        ring.iter()
            .copied()
            .filter(|chunk| !active.contains(chunk) && scope.owns_chunk(*chunk))
            .collect()
    }

    /// Whether a portal ticket makes `chunk` block ticking (as of the last active-chunk update
    /// of the whole world).
    pub(crate) fn portal_ticks_blocks_at(&self, chunk: Vector2<i32>) -> bool {
        let ring = self.portal_block_ticking.load();
        !ring.is_empty() && ring.contains(&chunk)
    }

    /// [`Self::portal_ticks_blocks_at`] for `scope`: a region reads the set taken at the start
    /// of its own tick.
    pub(crate) fn portal_ticks_blocks_in(
        &self,
        scope: &TickScope<'_>,
        chunk: Vector2<i32>,
    ) -> bool {
        match scope {
            TickScope::World => self.portal_ticks_blocks_at(chunk),
            TickScope::Region(region) => self
                .portal_block_ticking_regions
                .get(&region.region.id)
                .is_some_and(|ring| ring.contains(&chunk)),
        }
    }

    /// The portal tickets' block-ticking chunks as `scope` took them at its last active-chunk
    /// update.
    fn portal_block_ticking_of(&self, scope: &TickScope<'_>) -> Arc<FxHashSet<Vector2<i32>>> {
        match scope {
            TickScope::World => self.portal_block_ticking.load_full(),
            TickScope::Region(region) => self
                .portal_block_ticking_regions
                .get(&region.region.id)
                .map(|ring| Arc::clone(ring.value()))
                .unwrap_or_default(),
        }
    }

    /// Takes the portal tickets' block-ticking chunks for `scope`, once per tick together with
    /// its active chunks.
    fn refresh_portal_block_ticking(&self, scope: &TickScope<'_>) {
        let ring = self
            .portal_tickets
            .block_ticking_only(&FxHashSet::default());
        match scope {
            TickScope::World => {
                if !ring.is_empty() || !self.portal_block_ticking.load().is_empty() {
                    self.portal_block_ticking.store(Arc::new(ring));
                }
            }
            TickScope::Region(region) => {
                let owned: FxHashSet<_> = ring
                    .into_iter()
                    .filter(|chunk| region.owns(*chunk))
                    .collect();
                if owned.is_empty() {
                    self.portal_block_ticking_regions.remove(&region.region.id);
                } else {
                    self.portal_block_ticking_regions
                        .insert(region.region.id, Arc::new(owned));
                }
            }
        }
    }

    /// Updates which chunks of the whole world tick.
    pub fn update_active_chunks(self: &Arc<Self>) {
        self.update_active_chunks_in(&TickScope::World);
    }

    /// Updates which chunks of `scope` tick.
    pub fn update_active_chunks_in(self: &Arc<Self>, scope: &TickScope<'_>) {
        self.refresh_portal_block_ticking(scope);
        match scope {
            TickScope::World => self.update_world_active_chunks(),
            TickScope::Region(region) => self.update_region_active_chunks(region),
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "active chunk tracking combines players and force tickets"
    )]
    fn update_world_active_chunks(self: &Arc<Self>) {
        let sim_dist = self.server.upgrade().map_or(16, |s| {
            s.advanced_config.networking.java.simulation_distance.get()
        }) as i32;
        let players = self.players.load();
        let mut forced_chunks = self
            .forced_chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        forced_chunks.extend(
            self.game_test_forced_chunks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .keys()
                .copied(),
        );
        forced_chunks.extend(self.portal_tickets.simulated_chunks());
        if let Some(fight) = &self.dragon_fight {
            let fight = fight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            forced_chunks.extend(fight.ticket_chunks());
        }
        let mut tracker = self
            .active_chunk_tracker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut active_chunks = self
            .active_chunks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut newly_active = Vec::new();
        let mut migrations = Vec::new();
        let mut loaded_for_poi = FxHashSet::default();
        let mut unreadable = FxHashSet::default();
        let mut current_players = FxHashSet::default();

        let spectators_generate_chunks =
            self.level_info.load().game_rules.spectators_generate_chunks;

        for player in players.iter() {
            if player.is_spectator() && !spectators_generate_chunks {
                continue;
            }
            let id = player.gameprofile.id;
            current_players.insert(id);
            tracker.update_player(
                id,
                ActivePlayerArea {
                    center: player.get_entity().chunk_pos.load(),
                    simulation_distance: sim_dist,
                },
                Arc::make_mut(&mut active_chunks),
                &mut newly_active,
            );
        }
        let removed_players: Vec<_> = tracker
            .players
            .keys()
            .filter(|id| !current_players.contains(id))
            .copied()
            .collect();
        for id in removed_players {
            tracker.remove_player(id, Arc::make_mut(&mut active_chunks));
        }
        tracker.sync_forced_chunks(
            &forced_chunks,
            Arc::make_mut(&mut active_chunks),
            &mut newly_active,
        );

        for pos in newly_active {
            loaded_for_poi.insert(pos);
            if self.level.is_chunk_loaded(&pos) && tracker.loaded_active_chunks.insert(pos) {
                migrations.push(pos);
            }
        }
        for change in self.level.loaded_chunk_changes() {
            match change {
                pumpkin_world::level::LoadedChunkChange::Loaded(pos) => {
                    self.level.resume_scheduled_ticks(pos);
                    self.loaded_chunks_to_announce.push(pos);
                    loaded_for_poi.insert(pos);
                    if self.level.is_chunk_unreadable(&pos) {
                        unreadable.insert(pos);
                    }
                    if active_chunks.contains(&pos)
                        && self.level.is_chunk_loaded(&pos)
                        && tracker.loaded_active_chunks.insert(pos)
                    {
                        migrations.push(pos);
                    }
                }
                pumpkin_world::level::LoadedChunkChange::Unloaded(pos) => {
                    if !self.level.is_chunk_loaded(&pos) {
                        tracker.loaded_active_chunks.remove(&pos);
                    }
                }
            }
        }
        let mut pending_migrations = FxHashSet::default();
        while let Some(pos) = self.pending_block_entity_migrations.pop() {
            pending_migrations.insert(pos);
        }
        for pos in pending_migrations {
            if active_chunks.contains(&pos) && self.level.is_chunk_loaded(&pos) {
                migrations.push(pos);
            }
        }
        drop(active_chunks);
        drop(tracker);
        let spawnable_chunks = self.count_natural_spawn_chunks(
            players
                .iter()
                .filter(|player| spectators_generate_chunks || !player.is_spectator())
                .map(|player| player.get_entity().chunk_pos.load()),
        );
        for pos in loaded_for_poi {
            self.index_test_instance_pois(pos);
        }
        for pos in migrations {
            self.migrate_pending_block_entities(pos);
            if !self.post_process_generation(pos) {
                self.pending_block_entity_migrations.push(pos);
            }
        }
        self.announce_loaded_chunks();
        if !unreadable.is_empty() {
            // These entities belong to the stored blocks. In the terrain generated in their
            // place they would suffocate or drop off walls, so they go back to storage.
            let world = self.clone();
            self.level
                .spawn_task(async move { world.unload_entities_in_chunks(&unreadable).await });
        }

        for pos in forced_chunks {
            if !self.level.is_chunk_loaded(&pos)
                || self.level.is_chunk_unreadable(&pos)
                || self
                    .level
                    .read_entity_chunk_sync(&pos, |chunk| chunk.live.load(Ordering::Acquire))
                    .unwrap_or(false)
            {
                continue;
            }
            let mut pending = self
                .pending_forced_entity_chunks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !pending.insert(pos) {
                continue;
            }
            drop(pending);
            let world = self.clone();
            if self
                .level
                .spawn_task(async move {
                    let chunk = world.level.get_entity_chunk(pos).await;
                    let pending = region_access::PendingForcedChunk(world.clone(), pos);
                    if world.is_forced_or_watched(pos) {
                        // The pending entry goes when the activation ran (it may be queued
                        // for the chunk's owner, S8).
                        world.activate_forced_entity_chunk_as_owner(chunk, pending);
                    }
                })
                .is_none()
            {
                self.pending_forced_entity_chunks
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&pos);
            }
        }

        self.spawn_state.store(Arc::new(SpawnState::new(
            spawnable_chunks,
            &self.entities,
            self,
        )));
    }

    fn process_poi_chunks(&self) {
        let mut chunks = Vec::new();
        if let Ok(receiver) = self.poi_chunk_receiver.try_lock() {
            for _ in 0..poi_scan::MAX_CHUNKS_PER_TICK {
                let Ok((_, chunk)) = receiver.try_recv() else {
                    break;
                };
                if let Some(chunk) = chunk.upgrade() {
                    chunks.push(chunk);
                }
            }
        }
        if chunks.is_empty() {
            return;
        }
        let mut storage = self
            .portal_poi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for chunk in chunks {
            poi_scan::scan_chunk(&mut storage, &chunk);
        }
    }

    fn count_natural_spawn_chunks(&self, player_chunks: impl Iterator<Item = Vector2<i32>>) -> i32 {
        self.natural_spawn_chunk_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .count(player_chunks.collect())
    }

    pub fn get_lighting_config(&self) -> LightingEngineConfig {
        self.server
            .upgrade()
            .map(|s| s.advanced_config.world.lighting)
            .unwrap_or_default()
    }

    /// Get the world folder name (e.g., `world`, `world_nether`, `world_the_end`).
    /// Falls back to "world" if the name cannot be determined.
    pub fn get_world_name(&self) -> &str {
        self.level
            .level_folder
            .root_folder
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("world")
    }

    /// The name of this world that no other world of the server has, as Paper names worlds: all
    /// dimensions of the main save share its folder, so the nether and the end get a suffix.
    #[must_use]
    pub fn unique_name(&self) -> String {
        let folder = self.get_world_name();
        let shares_folder = self.dimension != Dimension::OVERWORLD
            && self.server.upgrade().is_some_and(|server| {
                std::path::Path::new(&server.basic_config.default_level_name)
                    .file_name()
                    .is_some_and(|main| main == folder)
            });
        unique_world_name(folder, self.dimension.minecraft_name, shares_folder)
    }

    /// The packet that points the compasses of the clients to the world spawn. Vanilla sends the
    /// one respawn point of the server (with its dimension) to every world, not the spawn a
    /// plugin set for a single dimension.
    #[must_use]
    pub fn spawn_position_packet(&self) -> CPlayerSpawnPosition {
        let info = self.level_info.load();
        CPlayerSpawnPosition::new(
            info.spawn_block(),
            info.spawn_yaw,
            info.spawn_pitch,
            info.spawn_dimension.clone(),
        )
    }

    /// Whether the world uses the data of the server, as the standard dimensions do.
    fn shares_level_info(&self) -> bool {
        self.server
            .upgrade()
            .is_some_and(|server| Arc::ptr_eq(&server.level_info, &self.level_info))
    }

    /// Returns the spawn block position and rotation of this world.
    #[must_use]
    pub fn get_spawn_location(&self) -> (BlockPos, f32, f32) {
        let level_info = self.level_info.load();
        if self.dimension != Dimension::OVERWORLD
            && self.shares_level_info()
            && let Some(spawn) = level_info
                .dimension_spawns
                .get(self.dimension.minecraft_name)
        {
            let [x, y, z] = spawn.pos;
            return (BlockPos::new(x, y, z), spawn.yaw, spawn.pitch);
        }
        (
            BlockPos::new(level_info.spawn_x, level_info.spawn_y, level_info.spawn_z),
            level_info.spawn_yaw,
            level_info.spawn_pitch,
        )
    }

    pub fn set_spawn_location(&self, pos: &BlockPos, yaw: f32, pitch: f32) {
        let is_other = self.dimension != Dimension::OVERWORLD && self.shares_level_info();
        self.level_info.rcu(|info| {
            let mut info = LevelData::clone(info);
            if is_other {
                let spawn = DimensionSpawn {
                    pos: [pos.0.x, pos.0.y, pos.0.z],
                    yaw,
                    pitch,
                };
                info.dimension_spawns
                    .insert(self.dimension.minecraft_name.to_string(), spawn);
            } else {
                (info.spawn_x, info.spawn_y, info.spawn_z) = (pos.0.x, pos.0.y, pos.0.z);
                (info.spawn_yaw, info.spawn_pitch) = (yaw, pitch);
            }
            info
        });
    }

    /// Tells a player who is about to change a chunk whose stored data could not be read that
    /// nothing done there is saved. Returns whether the chunk is such a stand-in.
    pub fn warn_unsaved_change(&self, player: &Player, position: &BlockPos) -> bool {
        let unsaved = self.level.is_chunk_unreadable(&position.chunk_position());
        if unsaved {
            player.send_system_message(&TextComponent::text(
                "This chunk could not be read from disk. Temporary terrain is shown, and changes to it are not saved.",
            ));
        }
        unsaved
    }

    #[must_use]
    pub fn is_in_spawn_protection(&self, player: &Player, position: &BlockPos) -> bool {
        let Some(server) = self.server.upgrade() else {
            return false;
        };

        let radius = server.basic_config.spawn_protection;
        if radius == 0 || self.dimension != Dimension::OVERWORLD || !self.shares_level_info() {
            return false;
        }

        let operators = server
            .data
            .operator_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if operators.ops.is_empty() || operators.get_entry(&player.gameprofile.id).is_some() {
            return false;
        }
        drop(operators);

        let radius = i32::try_from(radius).unwrap_or(i32::MAX);
        let spawn = self.get_spawn_location().0;
        let dx = (spawn.0.x - position.0.x).abs();
        let dz = (spawn.0.z - position.0.z).abs();

        dx <= radius && dz <= radius
    }

    pub async fn shutdown(&self) {
        self.shutdown_with(None).await;
    }

    /// [`Self::shutdown`]; with `cut`, the entities are those serialized in the final save
    /// cut ([`Self::shutdown_entities`], region mode, FINAL §3.12 step 4) instead of the live
    /// ones read now.
    pub(crate) async fn shutdown_with(&self, cut: Option<ShutdownEntities>) {
        // K3/K5, region mode: no Spawn stage hands out entities any more, and those that still
        // wait for their owner are written into their chunks' records after the entity save.
        let generated = if self.regions.get().is_some() {
            self.seal_generated().await
        } else {
            Vec::new()
        };
        self.save_forced_chunks().await;
        self.save_worldborder().await;
        self.save_scheduled_functions().await;
        self.save_dragon_fight().await;
        self.save_world_plugin_data().await;
        if let Some(cut) = cut {
            self.merge_entity_records_by_chunk(cut.groups, cut.chunks, false, &cut.strays)
                .await;
        } else {
            let entities = self.entities.load_full();
            self.save_entities_by_chunk(&entities, self.level.live_entity_chunk_positions(), false)
                .await;
        }
        self.store_generated_records(generated).await;

        // Save block POIs to disk.
        let save_result = self
            .portal_poi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .save_all();
        if let Err(e) = save_result {
            error!("Failed to save POI: {e}");
        }

        self.level.shutdown().await;
    }

    /// The in-memory half of a shutdown's entity save, taken inside the final save cut (S12):
    /// the records of every live entity by chunk and the live chunks to rebuild. Chunks `skip`
    /// names (those of a region excluded from the save) are neither rebuilt nor written; the
    /// entities standing in them are strays whose old records stay where they are.
    pub(crate) fn shutdown_entities(
        &self,
        skip: &dyn Fn(Vector2<i32>) -> bool,
    ) -> ShutdownEntities {
        let entities = self.entities.load_full();
        let chunks = self
            .level
            .live_entity_chunk_positions()
            .into_iter()
            .filter(|pos| !skip(*pos))
            .collect();
        let groups = entity_records_by_chunk(&entities, skip);
        let strays = entities
            .iter()
            .map(|entity| entity.get_entity())
            .filter(|base| !base.is_removed() && skip(base.chunk_pos.load()))
            .map(|base| base.entity_uuid)
            .collect();
        ShutdownEntities {
            groups,
            chunks,
            strays,
        }
    }

    /// Marks every live entity outside the chunks `skip` names as unloaded (S12, region-mode
    /// world unload, inside its save cut after [`Self::shutdown_entities`]): a portal or
    /// teleport task that comes later cannot move one out of the unloaded world any more (its
    /// discard fails), so none is saved twice, and a tick that resumes skips them.
    pub(crate) fn retire_entities(&self, skip: &dyn Fn(Vector2<i32>) -> bool) {
        self.retired.store(true, Ordering::Release);
        for entity in self.entities.load().iter() {
            let base = entity.get_entity();
            if skip(saved_chunk_pos(entity.as_ref())) {
                continue;
            }
            if base
                .removal_reason
                .compare_exchange(None, Some(RemovalReason::UnloadedToChunk))
                .is_ok()
            {
                base.removed.store(true, Ordering::Release);
            }
        }
    }

    /// Whether the world was unloaded in region mode after its save cut: an entity that changes
    /// into it now would be saved nowhere, so `change_world` refuses it (S12).
    #[must_use]
    pub fn is_retired(&self) -> bool {
        self.retired.load(Ordering::Acquire)
    }

    /// Adds the UUIDs of every entity this world's final cut serializes (those outside the
    /// chunks `skip` names, riders included) to `uuids` (S12, [`Self::drop_moved_records`]).
    pub(crate) fn saved_entity_uuids(
        &self,
        skip: &dyn Fn(Vector2<i32>) -> bool,
        uuids: &mut FxHashSet<uuid::Uuid>,
    ) {
        for entity in self.entities.load().iter() {
            let base = entity.get_entity();
            if !base.is_removed() && !skip(saved_chunk_pos(entity.as_ref())) {
                uuids.insert(base.entity_uuid);
            }
        }
    }

    /// The other half of the stray rule at the final cut (S12 fix): the chunks `skip` names (a
    /// region left out of the save) keep their records, but drop those of the entities in
    /// `moved`, which left that region since its last save and are saved in their new home now
    /// (else they would load twice). Riders in a kept record are dropped the same way.
    pub(crate) fn drop_moved_records(
        &self,
        skip: &dyn Fn(Vector2<i32>) -> bool,
        moved: &FxHashSet<uuid::Uuid>,
    ) {
        if moved.is_empty() {
            return;
        }
        for pos in self.level.live_entity_chunk_positions() {
            if !skip(pos) {
                continue;
            }
            let Some(chunk) = self.level.get_entity_chunk_sync(&pos) else {
                continue;
            };
            let mut data = chunk
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = data.len();
            data.retain(|record| {
                !record
                    .get_uuid("UUID")
                    .is_some_and(|uuid| moved.contains(&uuid))
            });
            let mut changed = data.len() != before;
            for record in data.iter_mut() {
                changed |= drop_moved_riders(record, moved);
            }
            if changed {
                chunk.mark_dirty(true);
            }
        }
    }

    /// Writes the entities of the live chunks to disk, while the world goes on.
    ///
    /// An entity can be in a chunk that is not live, if the simulation distance is larger than
    /// what the clients see. Nothing would remove a record there when the entity goes on or
    /// dies, so it would come back as a copy. Such an entity keeps its last record instead.
    pub(crate) async fn save_entities(&self) {
        let chunks = self.snapshot_entities(&|_| false);
        self.level.write_entity_chunks(chunks).await;
    }

    /// The in-memory half of [`Self::save_entities`]: serializes the entities of the live
    /// chunks into their chunks' records and returns the chunks to write. Region mode runs it
    /// inside the save cut (FINAL §3.12, S12), the write after the cut.
    ///
    /// The live chunks `skip` names are left as they are (the chunks of a region excluded from
    /// the save): their entities count as strays, so the chunk they left keeps their old record
    /// until their new home is written.
    pub(crate) fn snapshot_entities(
        &self,
        skip: &dyn Fn(Vector2<i32>) -> bool,
    ) -> Vec<(Vector2<i32>, SyncEntityChunk)> {
        // Before the entities: those of a chunk that goes live in between would be missing.
        let live_chunks = self.level.live_entity_chunk_positions().into_iter();
        let mut groups: FxHashMap<_, _> = live_chunks
            .filter(|pos| !skip(*pos))
            .map(|pos| (pos, Vec::new()))
            .collect();
        let mut strays = FxHashSet::default();
        for entity in self.entities.load().iter() {
            let base_entity = entity.get_entity();
            if base_entity.is_removed() || is_saved_as_passenger(entity.as_ref()) {
                continue;
            }
            if let Some(records) = groups.get_mut(&base_entity.chunk_pos.load()) {
                let mut nbt = NbtCompound::new();
                entity.write_nbt(&mut nbt);
                records.push(nbt);
            } else {
                strays.insert(base_entity.entity_uuid);
            }
        }

        let mut chunks = Vec::with_capacity(groups.len());
        for (pos, mut records) in groups {
            let Some(chunk) = self.level.get_entity_chunk_sync(&pos) else {
                continue;
            };
            let mut data = chunk
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // It was unloaded in the meantime, and that wrote newer records.
            if !chunk.live.load(Ordering::Acquire) {
                continue;
            }
            let is_stray = |record: &&NbtCompound| {
                let uuid = record.get_uuid("UUID");
                uuid.is_some_and(|uuid| strays.contains(&uuid))
            };
            records.extend(data.iter().filter(is_stray).cloned());
            if merge_entity_records(&mut data, true, records) {
                chunk.mark_dirty(true);
            }
            drop(data);
            chunks.push((pos, chunk));
        }
        chunks
    }

    /// Writes `entities` into the saved data of the chunks they are in. `entities` has all
    /// entities of `snapshot_chunks`, so those that are live are rebuilt from scratch, even when
    /// nothing is left in them. Other chunks keep their records.
    async fn save_entities_by_chunk(
        &self,
        entities: &[Arc<dyn EntityBase>],
        snapshot_chunks: impl IntoIterator<Item = Vector2<i32>>,
        unloading: bool,
    ) {
        let groups = entity_records_by_chunk(entities, &|_| false);
        self.merge_entity_records_by_chunk(
            groups,
            snapshot_chunks,
            unloading,
            &FxHashSet::default(),
        )
        .await;
    }

    /// The second half of [`Self::save_entities_by_chunk`]: puts the records of
    /// [`entity_records_by_chunk`] into the chunks. A rebuilt chunk keeps the old records of
    /// the entities in `strays` (S12: entities whose chunk a region excluded from the save holds,
    /// FINAL §3.12 stray rule). Empty `strays`: today's code.
    async fn merge_entity_records_by_chunk(
        &self,
        mut groups: FxHashMap<Vector2<i32>, Vec<NbtCompound>>,
        snapshot_chunks: impl IntoIterator<Item = Vector2<i32>>,
        unloading: bool,
        strays: &FxHashSet<uuid::Uuid>,
    ) {
        let snapshot_chunks: FxHashSet<_> = snapshot_chunks.into_iter().collect();
        for pos in &snapshot_chunks {
            groups.entry(*pos).or_default();
        }

        for (pos, mut records) in groups {
            let chunk = if records.is_empty() {
                let Some(chunk) = self.level.get_entity_chunk_sync(&pos) else {
                    continue;
                };
                chunk
            } else {
                self.level.get_entity_chunk(pos).await
            };
            let mut data = chunk
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let live = chunk.live.load(Relaxed);
            if !live && records.is_empty() {
                continue;
            }
            let rebuilt = live && snapshot_chunks.contains(&pos);
            if rebuilt && !strays.is_empty() {
                let is_stray = |record: &&NbtCompound| {
                    record
                        .get_uuid("UUID")
                        .is_some_and(|uuid| strays.contains(&uuid))
                };
                records.extend(data.iter().filter(is_stray).cloned());
            }
            if merge_entity_records(&mut data, rebuilt, records) {
                chunk.mark_dirty(true);
            }
            if unloading {
                // The records are now authoritative, even while the chunk stays cached for I/O.
                chunk.live.store(false, Ordering::Release);
            }
        }
    }

    /// Serializes the live block entities of a chunk back into that chunk's block
    /// entity data. The live map is the source of truth while a chunk is loaded, so
    /// this has to run before the chunk is written, or everything the entities did
    /// since they were loaded is lost.
    fn save_block_entities(&self, chunk: &ChunkData, unload: bool) {
        let chunk_pos = Vector2::new(chunk.x, chunk.z);
        let Some(block_entities) = self
            .block_entities
            .get(&chunk_pos)
            .map(|chunk_block_entities| chunk_block_entities.values().cloned().collect::<Vec<_>>())
        else {
            return;
        };

        for block_entity in block_entities {
            let position = block_entity.get_position();
            let nbt = self.saved_block_entity_nbt(block_entity.as_ref());
            let mut pending = chunk
                .pending_block_entities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // The block may be gone by now: `remove_block_entity` clears both maps under this lock.
            let is_live = self
                .block_entities
                .get(&chunk_pos)
                .and_then(|entities| entities.get(&position).cloned())
                .is_some_and(|live| Arc::ptr_eq(&live, &block_entity));
            if is_live && pending.get(&position) != Some(&nbt) {
                pending.insert(position, nbt);
                chunk.mark_dirty(true);
            }
        }
        if unload {
            // While the entry is locked, nobody can load a block entity and its data again
            self.block_entities.remove_if(&chunk_pos, |_, unloaded| {
                for position in unloaded.keys() {
                    self.unread_block_entity_tags.remove(position);
                    self.remove_block_entity_plugin_data(position);
                }
                true
            });
        }
    }

    pub(crate) fn saved_block_entity_nbt(&self, block_entity: &dyn BlockEntity) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        // S10 glue: stamps are saved as world-clock values (no-op in `global`); read and
        // converted with one owner lag, never across a merge.
        let epoch = self.clock_epoch_read();
        block_entity.write_internal(&mut nbt);
        self.block_entity_stamps_to_world(block_entity, &mut nbt);
        drop(epoch);
        if let Some(custom_data) = self
            .custom_block_entity_data
            .get(&block_entity.get_position())
            && !custom_data.is_empty()
        {
            nbt.put_compound("PumpkinCustomData", custom_data.clone());
        }
        if let Some(unread) = self
            .unread_block_entity_tags
            .get(&block_entity.get_position())
        {
            for (name, tag) in &unread.child_tags {
                if !nbt.has(name) {
                    nbt.put(name, tag.clone());
                }
            }
        }
        self.write_block_entity_plugin_data(&block_entity.get_position(), &mut nbt);
        nbt
    }

    /// Broadcasts an entity status update / event to all players tracking the specified entity,
    /// and to the entity itself if it is a player.
    /// Matching Vanilla's `ServerLevel.broadcastEntityEvent(entity, event)`.
    pub fn broadcast_entity_event(
        &self,
        entity: &Entity,
        java_status: EntityStatus,
        bedrock_status: ActorEventID,
    ) {
        let je_packet = CEntityStatus::new(entity.entity_id, java_status as i8);
        if bedrock_status == ActorEventID::None {
            self.send_to_tracking_players_and_self(entity, &je_packet);
        } else {
            let be_packet = SActorEvent {
                target_runtime_id: VarULong(entity.entity_id as u64),
                event_id: bedrock_status,
                data: VarInt(0),
                fire_at_position: None,
            };
            self.send_to_tracking_players_and_self_editioned(entity, &je_packet, &be_packet);
        }
    }

    /// Broadcasts a damage event to all players tracking the specified entity,
    /// and to the entity itself if it is a player.
    /// Matching Vanilla's `ServerLevel.broadcastDamageEvent(entity, source)`.
    pub fn broadcast_damage_event(
        &self,
        entity: &Entity,
        damage_type_id: i32,
        source_entity_id: Option<i32>,
        cause_entity_id: Option<i32>,
        position: Option<Vector3<f64>>,
    ) {
        let je_packet = CDamageEvent::new(
            entity.entity_id.into(),
            damage_type_id.into(),
            source_entity_id.map(Into::into),
            cause_entity_id.map(Into::into),
            position,
        );
        self.send_to_tracking_players_and_self(entity, &je_packet);
    }

    /// Sends an entity status update to all players tracking the specified entity.
    pub fn send_entity_status(
        &self,
        entity: &Entity,
        java_status: EntityStatus,
        bedrock_status: ActorEventID,
    ) {
        self.broadcast_entity_event(entity, java_status, bedrock_status);
    }

    pub fn send_remove_mob_effect(&self, entity: &Entity, effect_type: &'static StatusEffect) {
        let je_packet =
            CRemoveMobEffect::new(entity.entity_id.into(), VarInt(i32::from(effect_type.id)));

        let be_packet = pumpkin_protocol::bedrock::client::CMobEffect {
            target_runtime_id: VarULong(entity.entity_id as u64),
            event_id: pumpkin_protocol::bedrock::client::CMobEffect::EVENT_REMOVE,
            effect_id: VarInt(effect_type.to_bedrock_id()),
            effect_amplifier: VarInt(0),
            show_particles: false,
            effect_duration_ticks: VarInt(0),
            tick: VarULong(0),
            ambient: false,
        };
        self.send_to_tracking_players_and_self_editioned(entity, &je_packet, &be_packet);
    }

    // TODO: unused; use `effect::effect_update_packets` or remove it.
    pub fn send_add_mob_effect(&self, entity: &Entity, effect: &pumpkin_data::potion::Effect) {
        let mut flags: i8 = 0;
        if effect.ambient {
            flags |= 0x01;
        }
        if effect.show_particles {
            flags |= 0x02;
        }
        if effect.show_icon {
            flags |= 0x04;
        }

        let je_packet = CUpdateMobEffect::new(
            VarInt(entity.entity_id),
            VarInt(i32::from(effect.effect_type.id)),
            VarInt(i32::from(effect.amplifier)),
            VarInt(effect.duration),
            flags,
        );

        let be_packet = pumpkin_protocol::bedrock::client::CMobEffect {
            target_runtime_id: VarULong(entity.entity_id as u64),
            event_id: pumpkin_protocol::bedrock::client::CMobEffect::EVENT_ADD,
            effect_id: VarInt(effect.effect_type.to_bedrock_id()),
            effect_amplifier: VarInt(i32::from(effect.amplifier)),
            show_particles: effect.show_particles,
            effect_duration_ticks: VarInt(effect.duration),
            tick: VarULong(0),
            ambient: effect.ambient,
        };

        self.send_to_tracking_players_and_self_editioned(entity, &je_packet, &be_packet);
    }

    pub fn send_to_tracking_players<P: ClientPacket + Sync>(&self, entity: &Entity, packet: &P) {
        if let Some(tracked) = self.entity_tracker.get_tracked_entity(entity.entity_id) {
            tracked.send_to_tracking_players(packet, self);
        }
    }

    pub fn send_to_tracking_players_bedrock<P: BClientPacket + Sync>(
        &self,
        entity: &Entity,
        packet: &P,
    ) {
        if let Some(tracked) = self.entity_tracker.get_tracked_entity(entity.entity_id) {
            tracked.send_to_tracking_players_bedrock(packet, self);
        }
    }

    pub fn send_to_tracking_players_editioned<J: ClientPacket + Sync, B: BClientPacket + Sync>(
        &self,
        entity: &Entity,
        je_packet: &J,
        be_packet: &B,
    ) {
        if let Some(tracked) = self.entity_tracker.get_tracked_entity(entity.entity_id) {
            tracked.send_to_tracking_players_editioned(je_packet, be_packet, self);
        }
    }

    pub fn send_to_tracking_players_and_self<P: ClientPacket + Sync>(
        &self,
        entity: &Entity,
        packet: &P,
    ) {
        if let Some(tracked) = self.entity_tracker.get_tracked_entity(entity.entity_id) {
            tracked.send_to_tracking_players_and_self(packet, self);
        }
    }

    pub fn send_to_tracking_players_and_self_editioned<
        J: ClientPacket + Sync,
        B: BClientPacket + Sync,
    >(
        &self,
        entity: &Entity,
        je_packet: &J,
        be_packet: &B,
    ) {
        if let Some(tracked) = self.entity_tracker.get_tracked_entity(entity.entity_id) {
            tracked.send_to_tracking_players_and_self_editioned(je_packet, be_packet, self);
        } else if let Some(player) = self.get_player_by_id(entity.entity_id) {
            player.try_enqueue_packet_editioned(je_packet, be_packet);
        }
    }

    pub fn send_to_tracking_players_filtered<P: ClientPacket + Sync, F: Fn(&Player) -> bool>(
        &self,
        entity: &Entity,
        packet: &P,
        filter: F,
    ) {
        if let Some(tracked) = self.entity_tracker.get_tracked_entity(entity.entity_id) {
            tracked.send_to_tracking_players_filtered(packet, self, filter);
        }
    }

    pub fn send_to_tracking_players_filtered_editioned<
        J: ClientPacket + Sync,
        B: BClientPacket + Sync,
        F: Fn(&Player) -> bool,
    >(
        &self,
        entity: &Entity,
        je_packet: &J,
        be_packet: &B,
        filter: F,
    ) {
        if let Some(tracked) = self.entity_tracker.get_tracked_entity(entity.entity_id) {
            tracked.send_to_tracking_players_filtered_editioned(je_packet, be_packet, self, filter);
        }
    }

    /// The players that were sent `entity`.
    #[must_use]
    pub fn players_tracking(&self, entity: &Entity) -> Vec<Arc<Player>> {
        self.entity_tracker
            .get_tracked_entity(entity.entity_id)
            .map(|tracked| tracked.viewers())
            .unwrap_or_default()
    }

    #[must_use]
    pub fn is_tracked_by_any_player(&self, entity: &Entity) -> bool {
        self.entity_tracker
            .is_tracked_by_any_player(entity.entity_id)
    }

    pub fn set_difficulty(&self, difficulty: Difficulty) {
        self.level_info.rcu(|current_info| {
            let mut new_info = (**current_info).clone();
            new_info.difficulty = difficulty;
            new_info
        });
    }

    pub fn get_game_rule(&self, rule: &GameRule) -> GameRuleValue<i64, bool> {
        let level_info = self.level_info.load();
        match level_info.game_rules.get(rule) {
            GameRuleValue::Int(v) => GameRuleValue::Int(*v),
            GameRuleValue::Bool(v) => GameRuleValue::Bool(*v),
        }
    }

    /// Vanilla `GameRules.set`. Returns whether `value` was applied.
    pub fn set_game_rule(&self, rule: &GameRule, value: GameRuleValue<i64, bool>) -> bool {
        let current_info = self.level_info.load();
        if !current_info.is_game_rule_enabled(rule) {
            warn!("Tried to set invalid game rule '{rule}' to value '{value}'");
            return false;
        }
        let mut new_info = (**current_info).clone();
        match (new_info.game_rules.get_mut(rule), value) {
            (GameRuleValue::Int(target), GameRuleValue::Int(val)) => {
                if rule
                    .int_bounds()
                    .is_some_and(|(min, max)| !(i64::from(min)..=i64::from(max)).contains(&val))
                {
                    warn!("Game rule {rule} value {val} is out of range");
                    return false;
                }
                *target = val;
            }
            (GameRuleValue::Bool(target), GameRuleValue::Bool(val)) => {
                *target = val;
            }
            _ => return false,
        }
        self.level_info.store(Arc::new(new_info));
        match rule {
            GameRule::AdvanceTime => {
                let level_time = self
                    .level_time
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                level_time.send_time(self);
            }
            GameRule::ImmediateRespawn
            | GameRule::LimitedCrafting
            | GameRule::ReducedDebugInfo
            | GameRule::SpectatorsGenerateChunks => {
                if let Some(server) = self.server.upgrade() {
                    server.apply_game_rule(rule);
                }
            }
            _ => {}
        }
        true
    }

    pub fn add_synced_block_event(&self, pos: BlockPos, r#type: u8, data: u8) {
        let block = self.get_block(&pos).id;
        if let Some(regions) = self.regions.get() {
            self.assert_owned(pos.chunk_position(), "add_synced_block_event");
            if let Some(region) = regions.region_of_chunk(pos.chunk_position()) {
                let seq = regions.next_block_event_seq();
                region
                    .hot
                    .block_events
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(
                        seq,
                        BlockEvent {
                            pos,
                            block,
                            r#type,
                            data,
                        },
                    );
                return;
            }
        }
        self.synced_block_event_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(BlockEvent {
                pos,
                block,
                r#type,
                data,
            });
    }

    /// Vanilla `ServerLevel.runBlockEvents`, including the events that those events add.
    pub fn flush_synced_block_events(self: &Arc<Self>) {
        self.flush_synced_block_events_in(&TickScope::World);
    }

    /// [`Self::flush_synced_block_events`] for the block events of `scope`.
    pub fn flush_synced_block_events_in(self: &Arc<Self>, scope: &TickScope<'_>) {
        let mut not_ticking = Vec::new();
        while let Some((seq, event)) = scope.pop_block_event(self) {
            // Read per event: an event can change which chunks tick.
            let ticking = scope.ticks_chunk(self, event.pos.chunk_position());
            if !ticking {
                not_ticking.push((seq, event));
                continue;
            }
            scope.element(|| {
                let block = self.get_block(&event.pos);
                if block.id != event.block {
                    return;
                }
                if !self.block_registry.on_synced_block_event(
                    block,
                    self,
                    &event.pos,
                    event.r#type,
                    event.data,
                ) {
                    return;
                }
                let chunk_pos = event.pos.chunk_position();
                self.broadcast_to_chunk_editioned(
                    chunk_pos,
                    &CBlockEvent::new(
                        event.pos,
                        event.r#type,
                        event.data,
                        VarInt(block.id.as_u16() as i32),
                    ),
                    &CBedrockBlockEvent {
                        block_position: event.pos,
                        event_type: event.r#type.into(),
                        event_value: event.data.into(),
                    },
                );
            });
            scope.checkpoint();
        }
        scope.requeue_block_events(self, not_ticking);
    }

    /// Vanilla `ServerLevel.isHandlingTick`.
    pub fn is_handling_tick(&self) -> bool {
        if self.regions.get().is_some()
            && let Some(handling) =
                crate::server::regions::region::with_current_in(self.instance_id, |region| {
                    region.map(|region| region.hot.handling_tick.load(Relaxed))
                })
        {
            return handling;
        }
        self.handling_tick.load(Relaxed)
    }

    pub fn broadcast_java_clients<'a, P: ClientPacket>(
        packet: &P,
        recipients: impl Iterator<Item = &'a JavaClient>,
    ) {
        let mut packet_data = None;
        for recipient in recipients {
            let data = match &packet_data {
                Some(data) => data,
                None => {
                    match JavaClient::serialize_packet_for_version(packet, CURRENT_MC_VERSION) {
                        Ok(data) => packet_data.insert(data),
                        Err(pumpkin_protocol::ser::WritingError::UnsupportedVersion(_)) => return,
                        Err(err) => {
                            error!(
                                "Failed to serialize packet {} for version {:?}: {}",
                                std::any::type_name::<P>(),
                                CURRENT_MC_VERSION,
                                err
                            );
                            return;
                        }
                    }
                }
            };
            recipient.try_enqueue_packet(data.clone());
        }
    }

    pub(crate) fn broadcast_java_players<'a, P: ClientPacket>(
        packet: &P,
        players: impl Iterator<Item = &'a Arc<Player>>,
    ) {
        Self::broadcast_java_clients(
            packet,
            players.filter_map(|player| match player.client.as_ref() {
                ClientPlatform::Java(java_client) => Some(java_client),
                ClientPlatform::Bedrock(_) | ClientPlatform::SimulatedPlayer(_) => None,
            }),
        );
    }

    fn broadcast_bedrock_grouped<'a, P: BClientPacket>(
        packet: &P,
        recipients: impl Iterator<Item = &'a Arc<BedrockClient>>,
    ) {
        for recipient in recipients {
            match recipient.serialize_packet(packet) {
                Ok(packet_data) => recipient.try_enqueue_packet(packet_data),
                Err(err) => {
                    error!(
                        "Failed to serialize bedrock packet {}: {}",
                        std::any::type_name::<P>(),
                        err
                    );
                }
            }
        }
    }

    /// Broadcasts a packet to all connected players within the world.
    /// Please avoid this as we want to replace it with `broadcast_editioned`
    ///
    /// Sends the specified packet to every player currently logged in to the world.
    ///
    /// **Note:** This function acquires a lock on the `current_players` map, ensuring thread safety.
    pub fn broadcast_packet_all<P: ClientPacket>(&self, packet: &P) {
        let players = self.players.load();
        Self::broadcast_java_players(packet, players.iter());
    }

    /// Sends a change of the weather to the players who see the weather of the world. Like
    /// Paper, a player with an own downfall still gets the thunder.
    pub fn broadcast_weather_packet(&self, packet: &CGameEvent) {
        let thunder = packet.event == GameEvent::ThunderLevelChange as u8;
        let players = self.players.load();
        Self::broadcast_java_players(
            packet,
            players.iter().filter(|player| {
                player.get_player_weather().is_none_or(|own| {
                    thunder && own == crate::entity::player::PlayerWeather::Downfall
                })
            }),
        );
    }

    /// Whether it rains, and the rain and thunder levels clients show.
    pub fn weather_levels(&self) -> (bool, f32, f32) {
        let weather = self
            .weather
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            weather.raining,
            weather.rain_level.clamp(0.0, 1.0),
            weather.thunder_level.clamp(0.0, 1.0),
        )
    }

    pub fn broadcast_bedrock_all<P: BClientPacket>(&self, packet: &P) {
        let players = self.players.load();
        Self::broadcast_bedrock_grouped(
            packet,
            players.iter().filter_map(|p| match p.client.as_ref() {
                ClientPlatform::Bedrock(be) => Some(be),
                ClientPlatform::Java(_) | ClientPlatform::SimulatedPlayer(_) => None,
            }),
        );
    }

    pub fn broadcast_system_message(&self, message: &TextComponent, overlay: bool) {
        let je_packet = CSystemChatMessage::new(message, overlay);
        let be_packet = Self::component_to_bedrock_text(message);
        self.broadcast_editioned(&je_packet, &be_packet);
    }

    fn component_to_bedrock_text(message: &TextComponent) -> SText<'static> {
        match &*message.0.content {
            pumpkin_util::text::TextContent::Translate {
                translate,
                bedrock_translate,
                with,
            } => {
                let key = bedrock_translate.as_deref().unwrap_or(translate.as_ref());
                let parameters = with
                    .iter()
                    .map(pumpkin_util::text::TextComponentBase::to_bedrock_string)
                    .collect();
                SText::translation(message.0.to_bedrock_translation_message(key), parameters)
            }
            _ => SText::system_message(
                message
                    .0
                    .to_bedrock_legacy(pumpkin_util::translation::Locale::EnUs),
            ),
        }
    }

    pub fn broadcast_message(
        &self,
        message: &TextComponent,
        sender_name: &TextComponent,
        chat_type: u8,
        target_name: Option<&TextComponent>,
    ) {
        let be_packet = SText::new(message.clone().get_text(), sender_name.clone().get_text());
        let je_packet =
            CDisguisedChatMessage::new(message, (chat_type + 1).into(), sender_name, target_name);

        self.broadcast_editioned(&je_packet, &be_packet);
    }

    // This should replace broadcast_packet_all at some point
    pub fn broadcast_editioned<J: ClientPacket, B: BClientPacket>(
        &self,
        je_packet: &J,
        be_packet: &B,
    ) {
        let players = self.players.load();
        Self::broadcast_java_players(je_packet, players.iter());
        Self::broadcast_bedrock_grouped(
            be_packet,
            players.iter().filter_map(|p| match p.client.as_ref() {
                ClientPlatform::Bedrock(be) => Some(be),
                ClientPlatform::Java(_) | ClientPlatform::SimulatedPlayer(_) => None,
            }),
        );
    }

    pub fn broadcast_chat_message(
        &self,
        message: &crate::net::chat::PlayerChatMessage,
        is_filtered: impl Fn(&Player) -> bool,
        sender_player: Option<&Arc<Player>>,
        chat_type: VarInt,
        sender_name: &TextComponent,
        target_name: Option<&TextComponent>,
    ) {
        let tracked = crate::net::chat::OutgoingChatMessage::create(message.clone());
        let mut was_fully_filtered = false;

        let players = self.players.load();
        for player in players.iter() {
            let filtered = is_filtered(player);
            tracked.send_to_player(player, filtered, chat_type, sender_name, target_name);
            was_fully_filtered |= filtered && message.is_fully_filtered();
        }

        if was_fully_filtered && let Some(sender) = sender_player {
            let filter_notice =
                TextComponent::translate(pumpkin_data::translation::java::CHAT_FILTERED_FULL, [])
                    .color_named(pumpkin_util::text::color::NamedColor::Red)
                    .italic();
            sender.send_system_message(&filter_notice);
        }
    }

    pub fn broadcast_secure_player_chat(
        &self,
        sender: &Arc<Player>,
        chat_message: &SChatMessage<'_>,
        decorated_message: &TextComponent,
    ) {
        let messages_sent: i32 = sender
            .chat_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .messages_sent;
        let sender_last_seen = {
            let cache = sender
                .signature_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.last_seen.as_ref().to_vec()
        };

        let link = crate::net::chat::SignedMessageLink::new(
            messages_sent,
            sender.gameprofile.id,
            Uuid::nil(),
        );
        let signed_body = crate::net::chat::SignedMessageBody::new(
            chat_message.message.to_string(),
            chat_message.timestamp,
            chat_message.salt,
            sender_last_seen,
        );
        let player_chat_msg = crate::net::chat::PlayerChatMessage::new(
            link,
            chat_message.signature.map(std::convert::Into::into),
            signed_body,
            Some(decorated_message.clone()),
            crate::net::chat::FilterMask::PassThrough,
        );

        if let Some(server) = self.server.upgrade() {
            server.broadcast_chat_message(
                &player_chat_msg,
                Player::is_text_filtering_enabled,
                Some(sender),
                (RAW + 1).into(),
                &TextComponent::empty(),
                None,
            );
        }

        sender
            .chat_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .messages_sent += 1;
    }

    pub fn broadcast_packet_except_editioned<J: ClientPacket, B: BClientPacket>(
        &self,
        except: &[uuid::Uuid],
        je_packet: &J,
        be_packet: &B,
    ) {
        let players = self.players.load();
        Self::broadcast_java_players(
            je_packet,
            players
                .iter()
                .filter(|p| !except.contains(&p.gameprofile.id)),
        );
        Self::broadcast_bedrock_grouped(
            be_packet,
            players.iter().filter_map(|p| {
                if except.contains(&p.gameprofile.id) {
                    return None;
                }
                match p.client.as_ref() {
                    ClientPlatform::Bedrock(be_client) => Some(be_client),
                    ClientPlatform::Java(_) | ClientPlatform::SimulatedPlayer(_) => None,
                }
            }),
        );
    }

    /// Broadcasts the skin layers of a player, encoding the metadata for each Java client's own
    /// protocol version since the tracked data index differs between versions.
    fn broadcast_skin_parts<B: BClientPacket>(
        &self,
        except: &[uuid::Uuid],
        entity_id: i32,
        skin_parts: u8,
        be_packet: &B,
    ) {
        let players = self.players.load();
        let mut java_recipients = Vec::new();
        let mut bedrock_recipients = Vec::new();

        for p in players.iter() {
            if except.contains(&p.gameprofile.id) {
                continue;
            }
            match p.client.as_ref() {
                ClientPlatform::Java(java_client) => java_recipients.push(java_client),
                ClientPlatform::Bedrock(be_client) => bedrock_recipients.push(be_client),
                ClientPlatform::SimulatedPlayer(_) => {}
            }
        }

        if !java_recipients.is_empty() {
            let version = CURRENT_MC_VERSION;
            let mut buf = Vec::new();
            for meta in [
                Metadata::new(
                    pumpkin_data::tracked_data::player::PLAYER_MODE_CUSTOMISATION,
                    skin_parts,
                ),
                Metadata::new(
                    pumpkin_data::tracked_data::player::PLAYER_MODE_CUSTOMIZATION_ID,
                    skin_parts,
                ),
            ] {
                let _ = meta.write(&mut buf, &version);
            }
            buf.put_u8(255);
            let packet = CSetEntityMetadata::new(entity_id.into(), buf.into());
            Self::broadcast_java_clients(&packet, java_recipients.into_iter());
        }

        Self::broadcast_bedrock_grouped(be_packet, bedrock_recipients.into_iter());
    }

    /// Broadcasts a packet to all connected players within the world, excluding the specified players.
    ///
    /// Sends the specified packet to every player currently logged in to the world, excluding the players listed in the `except` parameter.
    ///
    /// **Note:** This function acquires a lock on the `current_players` map, ensuring thread safety.
    pub fn broadcast_packet_except<P: ClientPacket>(&self, except: &[uuid::Uuid], packet: &P) {
        let players = self.players.load();
        Self::broadcast_java_players(
            packet,
            players
                .iter()
                .filter(|candidate| !except.contains(&candidate.gameprofile.id)),
        );
    }

    pub fn spawn_particle(
        &self,
        position: Vector3<f64>,
        offset: Vector3<f32>,
        max_speed: f32,
        particle_count: i32,
        particle: Particle,
    ) {
        for player in self.players.load().iter() {
            player.spawn_particle(position, offset, max_speed, particle_count, particle);
        }
    }

    /// Like [`Self::spawn_particle`] for particles with options; `data` is their network form.
    pub fn spawn_particle_with_data(
        &self,
        position: Vector3<f64>,
        offset: Vector3<f32>,
        max_speed: f32,
        particle_count: i32,
        particle: Particle,
        data: &[u8],
    ) {
        self.broadcast_packet_all(&CParticle::new(
            false,
            false,
            position,
            offset,
            max_speed,
            particle_count,
            VarInt(particle as i32),
            data,
        ));
    }

    /// Spawns `minecraft:block` particles textured like the given block state.
    pub fn spawn_block_particle(
        &self,
        position: Vector3<f64>,
        offset: Vector3<f32>,
        max_speed: f32,
        particle_count: i32,
        state_id: u16,
    ) {
        let mut data = Vec::new();
        if VarInt(i32::from(state_id)).encode(&mut data).is_err() {
            return;
        }
        let packet = CParticle::new(
            false,
            false,
            position,
            offset,
            max_speed,
            particle_count,
            (pumpkin_data::particle::Particle::Block.to_id() as i32).into(),
            &data,
        );
        self.broadcast_packet_all(&packet);
    }

    /// Spawns `minecraft:item` particles textured like `stack`.
    pub fn spawn_item_particle(
        &self,
        position: Vector3<f64>,
        offset: Vector3<f32>,
        max_speed: f32,
        particle_count: i32,
        stack: &ItemStack,
    ) {
        let mut data = Vec::new();
        if ItemStackSerializer::from(stack.clone())
            .write(&mut data)
            .is_err()
        {
            return;
        }
        let packet = CParticle::new(
            false,
            false,
            position,
            offset,
            max_speed,
            particle_count,
            (pumpkin_data::particle::Particle::Item.to_id() as i32).into(),
            &data,
        );
        self.broadcast_packet_all(&packet);
    }

    pub fn play_sound(&self, sound: Sound, category: SoundCategory, position: &Vector3<f64>) {
        self.play_sound_raw(sound as u16, category, position, 1.0, 1.0);
    }

    pub fn play_sound_event(
        &self,
        sound: &pumpkin_data::data_component_impl::IdOr<
            pumpkin_data::data_component_impl::SoundEvent,
        >,
        category: SoundCategory,
        position: &Vector3<f64>,
    ) {
        self.play_sound_event_fine(sound, category, position, 1.0, 1.0);
    }

    pub fn play_sound_event_fine(
        &self,
        sound: &pumpkin_data::data_component_impl::IdOr<
            pumpkin_data::data_component_impl::SoundEvent,
        >,
        category: SoundCategory,
        position: &Vector3<f64>,
        volume: f32,
        pitch: f32,
    ) {
        let seed = rng().random::<i64>();
        let packet = CSoundEffect::new(
            data_to_proto_sound(sound),
            category,
            position,
            volume,
            pitch,
            seed,
        );
        self.broadcast_packet_all(&packet);
    }

    pub fn play_sound_event_expect(
        &self,
        player: &Player,
        sound: &pumpkin_data::data_component_impl::IdOr<
            pumpkin_data::data_component_impl::SoundEvent,
        >,
        category: SoundCategory,
        position: &Vector3<f64>,
    ) {
        let seed = rng().random::<i64>();
        let packet = CSoundEffect::new(
            data_to_proto_sound(sound),
            category,
            position,
            1.0,
            1.0,
            seed,
        );
        self.broadcast_packet_except(&[player.gameprofile.id], &packet);
    }

    pub fn play_sound_fine(
        &self,
        sound: Sound,
        category: SoundCategory,
        position: &Vector3<f64>,
        volume: f32,
        pitch: f32,
    ) {
        self.play_sound_raw(sound as u16, category, position, volume, pitch);
    }

    /// Plays a custom sound event by identifier for all players in range.
    pub fn play_custom_sound(
        &self,
        sound_name: &str,
        category: SoundCategory,
        position: &Vector3<f64>,
        volume: f32,
        pitch: f32,
    ) {
        let seed = rand::random::<i64>();
        let packet = CSoundEffect::new(
            pumpkin_protocol::IdOr::Value(pumpkin_protocol::SoundEvent {
                sound_name: sound_name.into(),
                range: None,
            }),
            category,
            position,
            volume,
            pitch,
            seed,
        );
        self.broadcast_packet_all(&packet);
    }

    /// Spawns a cluster of particles in the world for all players in range.
    pub fn spawn_particles(
        &self,
        particle: pumpkin_data::particle::Particle,
        pos: Vector3<f64>,
        count: u32,
        offset: Vector3<f32>,
        max_speed: f32,
    ) {
        let packet = CParticle::new(
            false,
            false,
            pos,
            offset,
            max_speed,
            count as i32,
            (particle.to_id() as i32).into(),
            &[],
        );
        self.broadcast_packet_all(&packet);
    }

    /// Plays a Bedrock level sound for players close enough to hear it.
    pub fn play_bedrock_level_sound(
        &self,
        sound_id: &str,
        position: &Vector3<f64>,
        extra_data: i32,
    ) {
        let packet = CLevelSoundEvent {
            sound_event: sound_id.to_string(),
            position: Vector3::new(position.x as f32, position.y as f32, position.z as f32),
            data: VarInt(extra_data),
            actor_identifier: String::new(),
            is_baby: false,
            is_global: false,
            actor_unique_id: 0,
            fire_at_position: None,
        };
        let chunk_pos = BlockPos::floored_v(*position).chunk_position();

        for player in self.players.load().iter() {
            if is_within_chebyshev_distance(chunk_pos, player.get_entity().chunk_pos.load(), 1)
                && let ClientPlatform::Bedrock(client) = player.client.as_ref()
                && let Ok(data) = client.serialize_packet(&packet)
            {
                client.try_enqueue_packet(data);
            }
        }
    }

    pub fn play_sound_expect(
        &self,
        player: &Player,
        sound: Sound,
        category: SoundCategory,
        position: &Vector3<f64>,
    ) {
        self.play_sound_raw_expect(player, sound as u16, category, position, 1.0, 1.0);
    }

    pub fn play_sound_raw(
        &self,
        sound_id: u16,
        category: SoundCategory,
        position: &Vector3<f64>,
        volume: f32,
        pitch: f32,
    ) {
        let seed = rand::rng().random::<i64>();
        self.play_sound_raw_with_seed(sound_id, category, position, volume, pitch, seed);
    }

    pub fn play_sound_raw_with_seed(
        &self,
        sound_id: u16,
        category: SoundCategory,
        position: &Vector3<f64>,
        volume: f32,
        pitch: f32,
        seed: i64,
    ) {
        let packet = CSoundEffect::new(IdOr::Id(sound_id), category, position, volume, pitch, seed);

        // Calculate the number of chunks the sound can be heard from based on its volume.
        let audible_chunks = f64::from(volume.max(1.0)).ceil() as i32;
        let chunk_pos = BlockPos::floored_v(*position).chunk_position();

        let players = self.players.load();
        let recipients = players.iter().filter(|p| {
            let center = p.get_entity().chunk_pos.load();
            // If the sound reaches their chunk, send it!
            is_within_chebyshev_distance(chunk_pos, center, audible_chunks)
        });

        Self::broadcast_java_players(&packet, recipients);
    }

    pub fn play_sound_raw_expect(
        &self,
        player: &Player,
        sound_id: u16,
        category: SoundCategory,
        position: &Vector3<f64>,
        volume: f32,
        pitch: f32,
    ) {
        let seed = rand::rng().random::<i64>();
        let packet = CSoundEffect::new(IdOr::Id(sound_id), category, position, volume, pitch, seed);

        let audible_chunks = f64::from(volume.max(1.0)).ceil() as i32;
        let chunk_pos = BlockPos::floored_v(*position).chunk_position();

        let players = self.players.load();
        let recipients = players.iter().filter(|p| {
            // Skip the expected player
            if p.gameprofile.id == player.gameprofile.id {
                return false;
            }

            let center = p.get_entity().chunk_pos.load();
            is_within_chebyshev_distance(chunk_pos, center, audible_chunks)
        });

        Self::broadcast_java_players(&packet, recipients);
    }

    pub fn play_block_sound(&self, sound: Sound, category: SoundCategory, position: BlockPos) {
        let new_vec = Vector3::new(
            f64::from(position.0.x) + 0.5,
            f64::from(position.0.y) + 0.5,
            f64::from(position.0.z) + 0.5,
        );
        self.play_sound(sound, category, &new_vec);
    }

    pub fn play_block_sound_expect(
        &self,
        player: &Player,
        sound: Sound,
        category: SoundCategory,
        position: BlockPos,
    ) {
        let new_vec = Vector3::new(
            f64::from(position.0.x) + 0.5,
            f64::from(position.0.y) + 0.5,
            f64::from(position.0.z) + 0.5,
        );
        self.play_sound_expect(player, sound, category, &new_vec);
    }

    /// Ticks the whole world: as one unit, or region by region when it runs in region scope.
    pub fn tick(self: &Arc<Self>, server: &Arc<Server>) {
        if let Some(regions) = self.regions.get() {
            let regions = regions.clone();
            self.tick_regions_lockstep(server, &regions);
            return;
        }
        self.tick_in(server, &TickScope::World);
    }

    /// Runs `turn` for every player of `players` in parallel. Each player gets its own range of
    /// sequential orders in list order, so the entities entering a section in its turn (the
    /// player itself, what it spawns) take the place vanilla's one-connection-after-another
    /// order gives them, not the one of the worker timing.
    pub(crate) fn par_player_turns(
        &self,
        players: &[Arc<Player>],
        turn: impl Fn(&Arc<Player>) + Sync,
    ) {
        let first = self.level.reserve_entity_tick_orders(players.len());
        players.par_iter().enumerate().for_each(|(index, player)| {
            order::with_section_order(first + index as u64 * order::ORDERS_PER_ENTITY, || {
                turn(player);
            });
        });
    }

    /// Ticks the part of the world that `scope` covers.
    #[expect(clippy::too_many_lines)]
    pub fn tick_in(self: &Arc<Self>, server: &Arc<Server>, scope: &TickScope<'_>) {
        let start = std::time::Instant::now();

        self.flush_block_updates_in(scope);
        #[cfg(test)]
        probe::mark("");
        // Scan newly loaded chunks for POIs before the packets, so `/locate poi` finds them.
        self.process_poi_chunks();
        // Vanilla `processPacketsAndTick` handles every player's queued packets before the level
        // tick advances time and runs scheduled ticks, and so before any player ticks.
        let t_packets = std::time::Instant::now();
        pumpkin_inventory::packet_lock::debug_assert_no_leaf_locks();
        let packet_players = scope.players(self);
        let packet_budget = crate::net::InboundBudget::default();
        scope.parallel(|| {
            self.par_player_turns(&packet_players, |player| {
                scope.player_element(player, TurnPhase::Packets, || {
                    player.process_inbound_packets(&packet_budget);
                    // Containers a player or a command changed update their comparators this tick.
                    self.flush_output_signal_queue();
                });
            });
        });
        let packet_elapsed = t_packets.elapsed();
        #[cfg(test)]
        probe::mark("packets");
        // Folia API phase 2: after the packets, the plugins' location tasks and the entity
        // schedulers of the region (Folia's `tickServer` order).
        if let TickScope::Region(tick) = scope {
            crate::server::regions::plugin_tasks::run_after_packets(
                server,
                &tick.regions,
                &tick.region,
            );
        }
        // Vanilla `TicketType.PORTAL` timeouts count once per level tick: here for the world
        // and for the only region of a world; with several regions the G phase counts them.
        if scope.world_steps() {
            self.portal_tickets.tick(&self.level);
        }
        self.update_active_chunks_in(scope);
        scope.handling_tick(self).store(true, Relaxed);
        if scope.world_steps() {
            self.worldborder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .tick();
        }
        self.tick_environment(scope);
        match scope {
            TickScope::World => raid::Raids::tick_all(&self.raids, self),
            TickScope::Region(region) => self.tick_region_raids(region),
        }

        let t_chunks = std::time::Instant::now();
        #[cfg(test)]
        probe::mark("pre_chunks");
        self.tick_chunks(scope);
        // Clients get the changes before the block events, which they simulate themselves.
        self.flush_block_updates_in(scope);
        self.flush_synced_block_events_in(scope);
        scope.handling_tick(self).store(false, Relaxed);
        let chunk_elapsed = t_chunks.elapsed();
        #[cfg(test)]
        probe::mark("chunks");

        let players = scope.players(self);
        let player_count = players.len();

        let t_players = std::time::Instant::now();
        pumpkin_inventory::packet_lock::debug_assert_no_leaf_locks();
        scope.parallel(|| {
            self.par_player_turns(&players, |player| {
                scope.player_element(player, TurnPhase::PlayerTick, || player.tick(server));
            });
        });
        // A region leaves the cache to G, which clears it once per G tick (FINAL §3.3).
        if scope.is_world() {
            self.encoded_chunk_cache.clear();
        }
        // Vanilla `ServerPlayer.pushEntities`: one player after another, not while frozen
        if scope.runs_normally(server) {
            for player in players.iter() {
                scope.player_element(player, TurnPhase::Push, || player.push_entities());
            }
        }
        // One player after another, before entities move, like vanilla `doTick` after the
        // level tick
        for player in players.iter() {
            scope.player_element(player, TurnPhase::Touch, || touch_entities(self, player));
        }
        if scope.world_steps() {
            self.waypoints.tick(self);
        }
        let player_elapsed = t_players.elapsed();
        #[cfg(test)]
        probe::mark("players");

        let entities_to_tick = self.entities.load();
        let entity_count = entities_to_tick.len();
        let active_chunks = scope.active_chunks(self);
        let level_for_entities = self.level.clone();

        let t_entities = std::time::Instant::now();
        pumpkin_inventory::packet_lock::debug_assert_no_leaf_locks();
        #[cfg(test)]
        let probe_filter = probe::span("plan.filter");
        // The plain filter: each entity's chunk asked in parallel.
        let plain_filter = || -> Vec<_> {
            scope.parallel(|| {
                entities_to_tick
                    .par_iter()
                    .filter_map(|entity| {
                        let entity_chunk = entity.get_entity().chunk_pos.load();
                        if !active_chunks.contains(&entity_chunk) {
                            return None;
                        }
                        if !level_for_entities.is_chunk_loaded(&entity_chunk) {
                            return None;
                        }
                        Some((entity, entity_chunk))
                    })
                    .collect()
            })
        };
        // `tick_filter_chunk_memo` walks the list on this thread: up to a size where that
        // stays short.
        let memo_filter = pumpkin_util::lith::TICK_FILTER_CHUNK_MEMO.on()
            && entities_to_tick.len() <= TICK_FILTER_MEMO_MAX;
        let tickable: Vec<_> = if memo_filter {
            // Entities crowd into few chunks: each chunk is checked once, in list order.
            let mut chunks: FxHashMap<Vector2<i32>, bool> = FxHashMap::default();
            entities_to_tick
                .iter()
                .filter_map(|entity| {
                    let entity_chunk = entity.get_entity().chunk_pos.load();
                    let ticks = *chunks.entry(entity_chunk).or_insert_with(|| {
                        active_chunks.contains(&entity_chunk)
                            && level_for_entities.is_chunk_loaded(&entity_chunk)
                    });
                    ticks.then_some((entity, entity_chunk))
                })
                .collect()
        } else {
            plain_filter()
        };
        // Tests: the memo picks the same entities, in the same order, with the same chunks.
        #[cfg(test)]
        if memo_filter {
            let plain = plain_filter();
            assert!(
                plain.len() == tickable.len()
                    && plain.iter().zip(&tickable).all(|(a, b)| {
                        std::ptr::addr_eq(Arc::as_ptr(a.0), Arc::as_ptr(b.0)) && a.1 == b.1
                    }),
                "tick_filter_chunk_memo picked other entities than the plain filter"
            );
        }

        #[cfg(test)]
        drop(probe_filter);
        let despawns_in_peaceful = |entity: &dyn EntityBase| {
            !entity.get_entity().entity_type.allowed_in_peaceful && entity.get_mob().is_some()
        };
        let needs_ordered_entity_ticks = {
            let info = self.level_info.load();
            tickable.iter().any(|(entity, _)| {
                let base = entity.get_entity();
                // Rideable minecarts can board entities. Command block minecarts can
                // mount them or change difficulty during their turn.
                base.entity_type == &EntityType::MINECART
                    || (info.game_rules.command_blocks_work
                        && base.entity_type == &EntityType::COMMAND_BLOCK_MINECART)
                    || (info.difficulty == Difficulty::Peaceful
                        && despawns_in_peaceful(entity.as_ref()))
                    || base.has_vehicle()
            })
        };
        // Discarding a mob can dismount riders and release a leash at a saved position.
        // Entities that can affect each other tick in list order; separate islands run in
        // parallel.
        let islands_config = &server.advanced_config.world.entity_islands;
        let plan_islands = !needs_ordered_entity_ticks
            && !entity_islands::plugins_observe_entity_ticks(server)
            && self
                .island_schedule
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .should_plan(tickable.len());
        let islands = if plan_islands {
            let plan = |options: entity_islands::PlanOptions| {
                #[cfg(test)]
                let probe_reports = probe::span("plan.reports");
                let pass = entity_islands::PlanningPass::new(self, scope.region(), options.memo);
                let reports: Vec<_> = scope.parallel(|| {
                    tickable
                        .par_iter()
                        .map(|(entity, _)| {
                            scope.element(|| {
                                entity_islands::PlanningPass::report(
                                    pass.as_ref(),
                                    scope.lends(),
                                    || {
                                        entity_islands::EntityReach::of(
                                            entity.as_ref(),
                                            islands_config,
                                        )
                                    },
                                )
                            })
                        })
                        .collect()
                });
                drop(pass);
                let block_write_checks: Vec<_> = reports
                    .iter()
                    .zip(&tickable)
                    .map(|(report, (entity, _))| report.block_write_check(entity.as_ref()))
                    .collect();
                #[cfg(test)]
                drop(probe_reports);
                #[cfg(test)]
                let probe_resolve = probe::span("plan.resolve");
                let mut reaches =
                    entity_islands::resolve_with(reports, islands_config, options.lean)?;
                #[cfg(test)]
                drop(probe_resolve);
                #[cfg(test)]
                let probe_prune = probe::span("plan.prune");
                entity_islands::prune_block_writes_with(
                    self,
                    &mut reaches,
                    &block_write_checks,
                    options.lean,
                )?;
                #[cfg(test)]
                drop(probe_prune);
                #[cfg(test)]
                let probe_prep = probe::span("plan.prep");
                let nodes: Vec<_> = tickable
                    .iter()
                    .map(|(entity, _)| entity.get_entity().entity_id)
                    .zip(reaches)
                    .collect();
                // `tickable` is a subset of the list: as long, it is all of it.
                let idle_entities: Vec<_> =
                    if options.lean && tickable.len() == entities_to_tick.len() {
                        Vec::new()
                    } else {
                        let ticking: FxHashSet<i32> = nodes.iter().map(|(id, _)| *id).collect();
                        entities_to_tick
                            .iter()
                            .map(|entity| entity.get_entity())
                            .filter(|entity| !ticking.contains(&entity.entity_id))
                            .map(|entity| (entity.entity_id, entity.bounding_box.load()))
                            .collect()
                    };
                // Includes the vehicle, like the pickup area.
                let player_bodies: Vec<_> = players
                    .iter()
                    .map(|player| (player.get_entity().entity_id, pickup_body(player).0))
                    .collect();
                #[cfg(test)]
                drop(probe_prep);
                #[cfg(test)]
                let _probe_partition = probe::span("plan.partition");
                let mut islands = entity_islands::partition_with(
                    &nodes,
                    &idle_entities,
                    &player_bodies,
                    options.lean,
                )?;
                // Start the largest islands first.
                islands
                    .islands
                    .sort_by_key(|island| std::cmp::Reverse(island.len()));
                Some(islands)
            };
            let options = entity_islands::PlanOptions::current();
            #[cfg(test)]
            let lends = scope.lends();
            let islands = plan(options);
            #[cfg(test)]
            probe::check_plan(
                self,
                islands.as_ref().map(|islands| &islands.islands),
                || {
                    let other = plan(options.flipped()).map(|islands| islands.islands);
                    (scope.lends() == lends).then_some(other)
                },
            );
            let parallel = self
                .island_schedule
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record_plan(islands.as_ref().map_or(tickable.len(), |islands| {
                    islands.islands.first().map_or(0, Vec::len)
                }));
            islands.filter(|_| parallel)
        } else {
            None
        };
        let first_order = self.level.reserve_entity_tick_orders(tickable.len());
        #[cfg(test)]
        probe::mark("entity_plan");
        let set_turn_order = |index: usize| {
            order::set_entity_order(Some(first_order + index as u64 * order::ORDERS_PER_ENTITY));
        };

        let discard_peaceful_mob = |index: usize| {
            // Use the mob's original turn order for spawns and scheduled block or fluid ticks.
            let (entity, _) = &tickable[index];
            set_turn_order(index);
            // Paper Mob.checkDespawn (Mob.java:797): discard(DESPAWN).
            entity
                .get_entity()
                .fire_remove_event(crate::entity::EntityRemoveCause::Despawn);
            if self.discard_entity(entity.as_ref()) {
                let base = entity.get_entity();
                // Java advances the tick count and handles the leash after discarding the mob.
                base.tick_count.fetch_add(1, Relaxed);
                base.tick_leash(entity.as_ref());
                // Release the holder even when a plugin vetoes the lead drop.
                base.remove_leash();
            }
        };
        let should_discard = |index: usize| {
            despawns_in_peaceful(tickable[index].0.as_ref())
                && self.level_info.load().difficulty == Difficulty::Peaceful
        };
        if let Some(islands) = islands {
            // A late switch to Peaceful can require removals with unbounded effects.
            // Skip the mob's turn. Other entities can still find, damage, or kill it
            // before the serial discard runs.
            let mut deferred: Vec<_> = scope.parallel(|| {
                islands
                    .islands
                    .par_iter()
                    .with_max_len(1)
                    .flat_map_iter(|island| {
                        let mut deferred = Vec::new();
                        for &index in island {
                            if tickable[index].0.get_entity().is_removed() {
                                continue;
                            }
                            if should_discard(index) {
                                deferred.push(index);
                            } else {
                                #[cfg(debug_assertions)]
                                entity_islands::enter(
                                    &islands,
                                    tickable[index].0.get_entity().entity_id,
                                );
                                set_turn_order(index);
                                let entity = tickable[index].0.as_ref();
                                scope.entity_element(entity, || tick_entity(entity, server));
                            }
                        }
                        order::set_entity_order(None);
                        #[cfg(debug_assertions)]
                        entity_islands::leave();
                        deferred
                    })
                    .collect()
            });
            deferred.sort_unstable();
            for index in deferred {
                scope.element(|| discard_peaceful_mob(index));
                scope.checkpoint();
            }
            order::set_entity_order(None);
            // Position riders outside the parallel workers, including links established
            // externally after the tick was planned.
            pumpkin_inventory::packet_lock::debug_assert_no_leaf_locks();
            scope.parallel(|| {
                tickable.par_iter().for_each(|(entity, _)| {
                    scope.element(|| {
                        if !entity.is_passenger() && entity.get_entity().has_passengers() {
                            crate::entity::ride_tick_riders(entity.as_ref());
                        }
                    });
                });
            });
        } else {
            let _push_batch = entity_index::crowd_push::enter(
                self,
                server,
                scope,
                &tickable,
                needs_ordered_entity_ticks,
            );
            let mut sensor_scope =
                crate::entity::ai::brain::sensing::shared_queries::SerialSensorScope::enter(
                    self,
                    scope,
                    &tickable,
                );
            let ticking = std::cell::OnceCell::new();
            for (index, (entity, _)) in tickable.iter().enumerate() {
                // Never join a worker inside an entity turn or with its brain locked.
                if index.is_multiple_of(64) && let Some(sensors) = &mut sensor_scope {
                    sensors.advance(scope, index);
                }
                let base = entity.get_entity();
                if base.is_removed() {
                    continue;
                }
                if should_discard(index) {
                    scope.element(|| discard_peaceful_mob(index));
                    scope.checkpoint();
                    continue;
                }
                // Vanilla still checks despawn at the rider's own slot. Its gameplay
                // tick happens when its vehicle reaches the passenger tree.
                if base.get_vehicle().is_some_and(|vehicle| {
                    // A plugin can mount an entity on a player. A root player runs in
                    // the player phase, so its passenger still needs a list turn.
                    let vehicle_can_tick_passengers =
                        vehicle.get_player().is_none() || vehicle.is_passenger();
                    let vehicle = vehicle.get_entity();
                    vehicle_can_tick_passengers
                        && !vehicle.is_removed()
                        && vehicle.has_passenger(base.entity_id)
                }) {
                    continue;
                }
                set_turn_order(index);
                scope.entity_element(entity.as_ref(), || {
                    tick_entity(entity.as_ref(), server);
                    if !base.is_removed() && base.has_passengers() {
                        let ticking = ticking.get_or_init(|| {
                            tickable
                                .iter()
                                .map(|(entity, _)| entity.get_entity().entity_id)
                                .collect()
                        });
                        tick_passengers(entity.as_ref(), ticking, server);
                    }
                });
                scope.checkpoint();
            }
            order::set_entity_order(None);
        }
        self.order_tick_spawns(scope);
        let entity_elapsed = t_entities.elapsed();
        #[cfg(test)]
        probe::mark("entity_ticks");

        // Like vanilla `sendChanges`: before the next tick's packets
        for player in players.iter() {
            player.send_velocity_changes();
        }
        scope.parallel(|| self.entity_tracker.update_all(self, scope));
        #[cfg(test)]
        probe::mark("tracker");

        let mut ordered_block_entities = Vec::new();
        // Portal tickets' block-ticking ring: block entities tick there too.
        for chunk_pos in &self.portal_block_ticking_in(scope, &active_chunks) {
            if let Some(chunk_block_entities) = self.block_entities.get(chunk_pos) {
                ordered_block_entities.extend(chunk_block_entities.ordered());
            }
        }
        if self.block_entities.len() < active_chunks.len() {
            for chunk_block_entities in &self.block_entities {
                if active_chunks.contains(chunk_block_entities.key()) {
                    ordered_block_entities.extend(chunk_block_entities.ordered());
                }
            }
        } else {
            for chunk_pos in active_chunks.iter() {
                if let Some(chunk_block_entities) = self.block_entities.get(chunk_pos) {
                    ordered_block_entities.extend(chunk_block_entities.ordered());
                }
            }
        }
        ordered_block_entities.sort_unstable_by_key(|(order, _)| *order);
        let block_entities: Vec<_> = ordered_block_entities
            .into_iter()
            .map(|(_, block_entity)| block_entity)
            .collect();
        let block_entity_count = block_entities.len();

        let t_be = std::time::Instant::now();
        tick_regions::run_in_regions(
            scope,
            &block_entities,
            |be| be.get_position().chunk_position(),
            |be| {
                self.assert_owned(be.get_position().chunk_position(), "block entity tick");
                if !self.block_entity_fits(be.as_ref()) {
                    return;
                }
                be.tick(self);
                // Vanilla `setChanged` updates comparators during the tick, not after the phase.
                self.flush_output_signal_queue();
            },
        );
        // Catches changes no drain saw, e.g. from a plugin task.
        self.flush_comparator_updates(&block_entities);
        let block_entity_elapsed = t_be.elapsed();
        #[cfg(test)]
        probe::mark("block_entities");

        self.level
            .chunk_loading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .send_change();

        // The fight belongs to the region that owns the arena (FINAL §3.3).
        if let Some(ref fight_mutex) = self.dragon_fight
            && scope.owns_chunk(Vector2::new(0, 0))
        {
            dragon_fight::DragonFight::tick(fight_mutex, self);
        }

        if !scope.is_world() {
            // FINAL §3.6 "end": the region's own changes go out with this tick.
            self.flush_block_updates_in(scope);
        }

        let total_elapsed = start.elapsed();
        #[cfg(test)]
        probe::mark("end");
        if total_elapsed.as_millis() > 50 {
            debug!(
                "Slow Tick [{}ms]: Packets: {:?} | Chunks: {:?} | Players({}): {:?} | Entities({}): {:?} | Block Entities({}): {:?}",
                total_elapsed.as_millis(),
                packet_elapsed,
                chunk_elapsed,
                player_count,
                player_elapsed,
                entity_count,
                entity_elapsed,
                block_entity_count,
                block_entity_elapsed,
            );
        }
    }

    fn send_block_updated(
        &self,
        position: &BlockPos,
        old_state: BlockStateId,
        new_state: BlockStateId,
    ) {
        self.register_block_change(*position, new_state);
        // Extracted collision lists are canonical VoxelShape.toAabbs() geometry.
        if old_state.to_state().collision_shapes == new_state.to_state().collision_shapes {
            return;
        }
        let ticking = {
            let active = self
                .active_chunks
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            active.contains(&position.chunk_position())
        };
        if !ticking {
            return;
        }
        #[cfg(test)]
        let _probe = probe::span("nav.block_changed");
        let sequence = self
            .navigation_change_sequence
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        let entities = self.entities.load_full();
        for entity in entities.iter() {
            if let Some(mob) = entity.get_mob() {
                mob.get_mob_entity()
                    .on_navigation_block_changed(*position, self.uuid, sequence);
            }
        }
    }

    pub fn register_block_change(&self, position: BlockPos, block_state_id: BlockStateId) {
        if let Some(region) = self.region_of_chunk(position.chunk_position()) {
            region
                .hot
                .unsent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(position, block_state_id);
            return;
        }
        self.unsent_block_changes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(position, block_state_id);
    }

    /// Queues block state changes for broadcast to nearby players.
    ///
    /// Call [`flush_block_updates`](Self::flush_block_updates) afterward to send the packets.
    pub fn queue_block_updates(&self, changes: &[(BlockPos, BlockStateId)]) {
        if self.regions.get().is_some() {
            for (pos, state_id) in changes {
                self.register_block_change(*pos, *state_id);
            }
            return;
        }
        let mut guard = self
            .unsent_block_changes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (pos, state_id) in changes {
            guard.insert(*pos, *state_id);
        }
    }

    /// Sends every queued block change of this world: the world's own and, in region scope,
    /// every region's.
    pub fn flush_block_updates(&self) {
        self.flush_block_updates_world_only();
        if let Some(regions) = self.regions.get() {
            for region in regions.regions() {
                let changes = std::mem::take(
                    &mut *region
                        .hot
                        .unsent
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                self.send_block_changes(changes);
            }
        }
    }

    /// Sends the block changes queued for `scope`: the world's, or one region's.
    pub fn flush_block_updates_in(&self, scope: &TickScope<'_>) {
        match scope {
            TickScope::World => self.flush_block_updates(),
            TickScope::Region(region) => {
                let changes = std::mem::take(
                    &mut *region
                        .region
                        .hot
                        .unsent
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                self.send_block_changes(changes);
            }
        }
    }

    /// Sends the block changes queued in the world's own map (all of them in `global`).
    fn flush_block_updates_world_only(&self) {
        let changes = {
            let mut guard = self
                .unsent_block_changes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        self.send_block_changes(changes);
    }

    #[expect(clippy::too_many_lines)]
    fn send_block_changes(&self, changes: HashMap<BlockPos, BlockStateId>) {
        let mut block_state_updates_by_chunk_section: HashMap<
            Vector3<i32>,
            Vec<(BlockPos, BlockStateId)>,
        > = HashMap::new();
        for (position, changed_state_id) in changes {
            // Vanilla `ChunkHolder.broadcastChanges` sends the state of this moment.
            let block_state_id = self
                .get_block_state_id_if_loaded(&position)
                .unwrap_or(changed_state_id);
            let chunk_section = chunk_section_from_pos(&position);
            block_state_updates_by_chunk_section
                .entry(chunk_section)
                .or_default()
                .push((position, block_state_id));
        }

        // TODO: only send packet to players who have the chunks loaded
        // TODO: Send light updates to update the wire directly next to a broken block
        for (chunk_section, updates) in block_state_updates_by_chunk_section {
            if updates.is_empty() {
                continue;
            }
            let chunk_pos = Vector2::new(chunk_section.x, chunk_section.z);
            if updates.len() == 1 {
                let (block_pos, block_state_id) = updates[0];
                let be_block_id = BlockState::to_be_network_id(block_state_id);
                self.broadcast_to_chunk_editioned(
                    chunk_pos,
                    &CBlockUpdate::new(block_pos, i32::from(block_state_id.as_u16()).into()),
                    &pumpkin_protocol::bedrock::client::CUpdateBlock::new(block_pos, be_block_id),
                );
                if let Some(block_entity) = self.get_block_entity(&block_pos)
                    && let Some(nbt) = block_entity.chunk_data_nbt()
                {
                    let bytes = pumpkin_nbt::Nbt::from(nbt).write_unnamed();
                    self.broadcast_to_chunk(
                        chunk_pos,
                        &CBlockEntityData::new(
                            block_pos,
                            VarInt(block_entity.get_id() as i32),
                            bytes.as_ref().into(),
                        ),
                    );
                }
                if let Some(data) = self.bedrock_block_entity_data(block_state_id, block_pos) {
                    self.broadcast_to_chunk_bedrock(
                        chunk_pos,
                        &CBlockActorData::new(block_pos, data),
                    );
                }
            } else {
                let players = self.players.load();
                let mut java_recipients = Vec::new();

                let recipients = players.iter().filter(|p| {
                    p.watched_section
                        .load()
                        .is_within_distance(chunk_pos.x, chunk_pos.y)
                });

                let mut bedrock_packets = Vec::new();
                for (block_pos, block_state_id) in &updates {
                    let be_block_id = BlockState::to_be_network_id(*block_state_id);
                    let update_packet = pumpkin_protocol::bedrock::client::CUpdateBlock::new(
                        *block_pos,
                        be_block_id,
                    );
                    let actor_packet = self
                        .bedrock_block_entity_data(*block_state_id, *block_pos)
                        .map(|data| CBlockActorData::new(*block_pos, data));
                    bedrock_packets.push((update_packet, actor_packet));
                }

                let mut bedrock_recipients = Vec::new();
                for p in recipients {
                    match p.client.as_ref() {
                        ClientPlatform::Java(java_client) => java_recipients.push(java_client),
                        ClientPlatform::Bedrock(be_client) => {
                            bedrock_recipients.push(be_client);
                        }
                        ClientPlatform::SimulatedPlayer(_) => {}
                    }
                }

                for be_client in bedrock_recipients {
                    for (update_packet, actor_packet) in &bedrock_packets {
                        if let Ok(data) = be_client.serialize_packet(update_packet) {
                            be_client.try_enqueue_packet(data);
                        }
                        if let Some(actor_packet) = actor_packet
                            && let Ok(data) = be_client.serialize_packet(actor_packet)
                        {
                            be_client.try_enqueue_packet(data);
                        }
                    }
                }

                Self::broadcast_java_clients(
                    &CMultiBlockUpdate::new(&updates),
                    java_recipients.into_iter(),
                );

                for (block_pos, _) in &updates {
                    if let Some(block_entity) = self.get_block_entity(block_pos)
                        && let Some(nbt) = block_entity.chunk_data_nbt()
                    {
                        let bytes = pumpkin_nbt::Nbt::from(nbt).write_unnamed();
                        self.broadcast_to_chunk(
                            chunk_pos,
                            &CBlockEntityData::new(
                                *block_pos,
                                VarInt(block_entity.get_id() as i32),
                                bytes.as_ref().into(),
                            ),
                        );
                    }
                }
            }

            let mut bedrock_water_packets = Vec::new();
            for (block_pos, block_state_id) in &updates {
                let water_state = bedrock_water_state(*block_state_id);
                let packet = pumpkin_protocol::bedrock::client::CUpdateBlock::with_layer(
                    *block_pos,
                    BlockState::to_be_network_id(water_state),
                    1,
                );
                bedrock_water_packets.push(packet);
            }

            if !bedrock_water_packets.is_empty() {
                let players = self.players.load();
                let recipients = players.iter().filter(|player| {
                    player
                        .watched_section
                        .load()
                        .is_within_distance(chunk_pos.x, chunk_pos.y)
                });
                for player in recipients {
                    if let ClientPlatform::Bedrock(client) = player.client.as_ref() {
                        for packet in &bedrock_water_packets {
                            if let Ok(data) = client.serialize_packet(packet) {
                                client.try_enqueue_packet(data);
                            }
                        }
                    }
                }
            }
        }
    }

    /// The environment step of a tick: the world's own clock and weather for the whole world.
    pub fn tick_environment(self: &Arc<Self>, scope: &TickScope<'_>) {
        match scope {
            TickScope::World => self.advance_world_step(),
            TickScope::Region(region) => self.tick_region_environment(region),
        }
    }

    /// Advances world age, day time and weather, triggers autosave and memory cleaning, and
    /// skips the night when enough players sleep.
    pub fn advance_world_step(self: &Arc<Self>) {
        let mut is_autosave = false;
        let (is_night, time_of_day, world_age) = {
            let mut level_time = self
                .level_time
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let advance_time = self.level_info.load().game_rules.advance_time;
            // Vanilla `ServerLevel.tickTime`. Periodic `CUpdateTime` is
            // `forceGameTimeSynchronization` in `Server::tick_worlds`, *before*
            // this increment.
            level_time.tick(advance_time);
            (
                level_time.is_night(),
                level_time.time_of_day,
                level_time.world_age,
            )
        };
        // Without the time lock: cleaning the chunk maps locks all their shards, and only this
        // tick changes the time.
        {
            // Auto-save logic
            if world_age % 100 == 0 {
                self.level.should_unload.store(true, Relaxed);
                let cleaned_chunks = self.level.clean_memory();
                if !cleaned_chunks.is_empty() {
                    let world_clone = self.clone();
                    if let Some(server) = self.server.upgrade() {
                        server.spawn_task(async move {
                            world_clone.remove_entities_in_chunks(&cleaned_chunks).await;
                            world_clone.level.clean_entity_chunks(&cleaned_chunks);
                        });
                    }
                }
                // If autosave is configured and this tick will trigger an autosave, don't double notify
                if self.level.autosave_ticks == 0 {
                    self.level.level_channel.notify();
                } else {
                    let autosave = self.level.autosave_ticks as i64;
                    if autosave == 0 || world_age % autosave != 0 {
                        self.level.level_channel.notify();
                    }
                }
            }
            if self.level.autosave_ticks > 0 && self.level.save_enabled.load(Relaxed) {
                let autosave = self.level.autosave_ticks as i64;
                if autosave > 0 && world_age % autosave == 0 {
                    self.level.should_save.store(true, Relaxed);
                    self.level.level_channel.notify();
                    is_autosave = true;
                }
            }
        }
        if is_autosave && let Some(server) = self.server.upgrade() {
            server.autosave_world_data(self.clone());
        }

        let (weather_packets, should_reset_weather) = {
            let mut weather = self
                .weather
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let packets = weather.tick_weather(self);
            let should_reset = self.can_have_weather()
                && weather.should_advance_cycle(self)
                && (weather.raining || weather.thundering);
            (packets, should_reset)
        };
        for packet in weather_packets.iter().flatten() {
            self.broadcast_weather_packet(packet);
        }

        if self.should_skip_night() && is_night {
            let level_time = {
                let mut guard = self
                    .level_time
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let time = time_of_day + 24000;
                guard.set_time(time - time % 24000);
                guard.clone()
            };
            level_time.send_time(self);

            let players = self.players.load();
            // FINAL §3.7 step 5: with several regions G wakes players that other regions tick,
            // so the wake-up borrows their regions first (a core root; their beds too). In one
            // region, lockstep or `global` this is the plain loop.
            let mut targets = Vec::new();
            if self.regions.get().is_some() {
                for player in players.iter() {
                    targets.push(crate::server::regions::access::Target::Entity(
                        Arc::clone(player) as Arc<dyn crate::entity::EntityBase>,
                    ));
                    if let Some(bed) = player.sleeping_bed_pos.load() {
                        targets.push(crate::server::regions::access::Target::Chunk(
                            self.clone(),
                            bed.chunk_position(),
                        ));
                    }
                }
            }
            self.cross_region(&targets, || {
                for player in players.iter() {
                    player.wake_up();
                }
            });

            if should_reset_weather {
                let packet = self
                    .weather
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .reset_weather_cycle();
                if let Some(packet) = packet {
                    self.broadcast_weather_packet(&packet);
                }
            }
        }
    }

    #[expect(clippy::too_many_lines)]
    pub fn tick_chunks(self: &Arc<Self>, scope: &TickScope<'_>) {
        const BATCH_SIZE: usize = 32;
        const INHABITED_TIME_BATCH_SIZE: usize = 1024;
        let random_tick_speed = self.level_info.load().game_rules.random_tick_speed;

        let active_chunks = scope.active_chunks(self);
        let block_ticking = self.portal_block_ticking_in(scope, &active_chunks);
        let tick_data = match scope {
            TickScope::World => self.level.get_tick_data_in(
                &active_chunks,
                &block_ticking,
                random_tick_speed,
                |_| {},
            ),
            TickScope::Region(region) => {
                let check = crate::server::regions::gate::checks_enabled();
                self.level.get_tick_data_in(
                    &active_chunks,
                    &block_ticking,
                    random_tick_speed,
                    |chunk| {
                        if check {
                            region.regions.record_step(&region.region, chunk);
                        }
                    },
                )
            }
        };

        // 1. Block ticks in their order
        match scope {
            TickScope::World => self.level.set_running_block_ticks(&tick_data.block_ticks),
            // The only region of a world clears what is left, as the world tick does; with
            // several regions each replaces only its own chunks' entries.
            TickScope::Region(region) if region.world_steps => {
                self.level.set_running_block_ticks(&tick_data.block_ticks);
            }
            TickScope::Region(_) if block_ticking.is_empty() => self
                .level
                .set_running_block_ticks_scoped(&tick_data.block_ticks, &active_chunks),
            TickScope::Region(_) => {
                let mut owned = (*active_chunks).clone();
                owned.extend(block_ticking.iter().copied());
                self.level
                    .set_running_block_ticks_scoped(&tick_data.block_ticks, &owned);
            }
        }
        tick_regions::run_in_regions(
            scope,
            &tick_data.block_ticks,
            |tick| tick.position.chunk_position(),
            |tick| {
                let pos = &tick.position;
                self.level.finish_block_tick(pos, tick.value);
                let block = self.get_block(pos);
                if block == tick.value
                    && let Some(pumpkin_block) = self.block_registry.get_pumpkin_block(block.id)
                {
                    pumpkin_block.on_scheduled_tick(OnScheduledTickArgs {
                        world: self,
                        block,
                        position: pos,
                    });
                    // A dropper or crafter changed a container: comparators hear it now.
                    self.flush_output_signal_queue();
                }
            },
        );

        // 2. Fluid ticks in their order
        tick_regions::run_in_regions(
            scope,
            &tick_data.fluid_ticks,
            |tick| tick.position.chunk_position(),
            |tick| {
                let pos = &tick.position;
                let fluid = self.get_fluid(pos);
                if fluid.matches_type(tick.value)
                    && let Some(pumpkin_fluid) = self.block_registry.get_pumpkin_fluid(fluid.id)
                {
                    pumpkin_fluid.on_scheduled_tick(self, fluid, pos);
                }
            },
        );

        // 3. Parallel Random Ticks via Rayon
        pumpkin_inventory::packet_lock::debug_assert_no_leaf_locks();
        let world = self.clone();
        scope.parallel(|| {
            tick_data
                .random_ticks
                .par_chunks(BATCH_SIZE)
                .for_each(|batch| {
                    scope.element(|| {
                        let world = world.clone();
                        for scheduled_tick in batch {
                            let pos = scheduled_tick.position;
                            let (block, fluid) =
                                match (scheduled_tick.tick_block, scheduled_tick.tick_fluid) {
                                    (true, true) => {
                                        let (b, f) = world.get_block_and_fluid(&pos);
                                        (Some(b), Some(f))
                                    }
                                    (true, false) => (Some(world.get_block(&pos)), None),
                                    (false, true) => (None, Some(world.get_fluid(&pos))),
                                    (false, false) => (None, None),
                                };

                            if let Some(block) = block
                                && let Some(pumpkin_block) =
                                    world.block_registry.get_pumpkin_block(block.id)
                            {
                                pumpkin_block.random_tick(RandomTickArgs {
                                    world: &world,
                                    block,
                                    position: &pos,
                                });
                            }

                            if let Some(fluid) = fluid
                                && let Some(pumpkin_fluid) =
                                    world.block_registry.get_pumpkin_fluid(fluid.id)
                            {
                                pumpkin_fluid.random_tick(fluid, &world, &pos);
                            }
                        }
                    });
                });
        });

        // 4. Calculate Spawn List (Sequential setup)
        let spawn_state = self.scope_spawn_state(scope);
        let (spawn_mobs, spawn_monsters, peaceful) = {
            let lock = self.level_info.load();
            (
                lock.game_rules.spawn_mobs,
                lock.game_rules.spawn_monsters,
                lock.difficulty == Difficulty::Peaceful,
            )
        };
        let spawn_enemies = !peaceful && spawn_monsters && spawn_mobs;
        let spawn_list = spawn_list_for_tick(self, &spawn_state, spawn_mobs, spawn_enemies);

        // 5. Chunk Weather (thunder, ice, snow, cauldron precipitation)
        for &chunk_pos in active_chunks.iter() {
            scope.element(|| self.tick_chunk_weather(chunk_pos, random_tick_speed));
            scope.checkpoint();
        }

        // 6. Sequential Chunk Spawners (vanilla `tickSpawningChunks`)
        if !spawn_list.is_empty() {
            let mut spawning_chunks = Vec::new();
            for pos in active_chunks.iter() {
                if let Some(chunk) = self.level.read_chunk_sync(pos, std::clone::Clone::clone) {
                    spawning_chunks.push((*pos, chunk));
                }
            }

            spawning_chunks.shuffle(&mut rng());

            for (pos, chunk) in spawning_chunks {
                scope.element(|| self.tick_spawning_chunk(pos, &chunk, &spawn_list, &spawn_state));
                scope.checkpoint();
            }
        }

        // The special spawners run once per world, with the world's own clock (G runs them in a
        // world with several regions).
        if scope.world_steps() {
            self.tick_special_spawners(spawn_mobs, spawn_enemies);
        }

        // Batch these cheap lookups and atomic increments to avoid waking Rayon
        // workers for tiny tasks every tick, while retaining parallelism for large sets.
        let loaded_chunks = self.level.loaded_chunks.clone();
        // `ChunkMap.playerIsCloseEnoughForSpawning`: forced chunks far from players do not count.
        let player_positions: Vec<_> = scope
            .players(self)
            .iter()
            .filter(|player| !player.is_spectator())
            .map(|player| player.position())
            .collect();
        let active_chunks_vec: Vec<_> = active_chunks
            .iter()
            .filter(|pos| {
                let center_x = f64::from((pos.x << 4) + 8);
                let center_z = f64::from((pos.y << 4) + 8);
                player_positions.iter().any(|player| {
                    (center_x - player.x).powi(2) + (center_z - player.z).powi(2) < 128.0 * 128.0
                })
            })
            .copied()
            .collect();
        // FINAL R2: this runs in the driver's element; where no rayon join is allowed (inside a
        // counted element in region mode, B1) the whole loop stays one job on this thread.
        active_chunks_vec
            .par_iter()
            .with_min_len(INHABITED_TIME_BATCH_SIZE.max(crate::world::tick_scope::par_min_len()))
            .for_each(|pos| {
                if let Some(chunk) = loaded_chunks.get(pos) {
                    chunk.inhabited_time.fetch_add(1, Relaxed);
                }
            });
    }

    /// Vanilla's `customSpawners` (phantoms, patrols, cats, village sieges, wandering traders):
    /// once per overworld tick.
    fn tick_special_spawners(self: &Arc<Self>, spawn_mobs: bool, spawn_enemies: bool) {
        if spawn_mobs && self.dimension == Dimension::OVERWORLD {
            self.phantom_spawner.tick(self, spawn_enemies);
            self.patrol_spawner.tick(self, spawn_enemies);
            self.cat_spawner.tick(self);
            self.village_siege.tick(self, spawn_enemies);
            self.wandering_trader_spawner.tick(self);
        }
    }

    /// [`Self::tick_special_spawners`] with the game rules read now: the G phase of a world with
    /// several regions (FINAL §3.7 step 5).
    pub(super) fn tick_special_spawners_now(self: &Arc<Self>) {
        let (spawn_mobs, spawn_monsters, peaceful) = {
            let info = self.level_info.load();
            (
                info.game_rules.spawn_mobs,
                info.game_rules.spawn_monsters,
                info.difficulty == Difficulty::Peaceful,
            )
        };
        let tick = || {
            self.tick_special_spawners(spawn_mobs, !peaceful && spawn_monsters && spawn_mobs);
        };
        // FINAL §3.3: G runs them as a core root; each spawner borrows the region of the player
        // it picks (`special_spawner_picks`) before it reads or spawns around them. Only in a
        // tick where a spawner may pick a player (a timer runs out): the other ticks only count
        // their timers down, and G must not wait for the main token every tick (while a chain
        // holds it, the world's time would stop with G).
        match self.server.upgrade() {
            Some(server)
                if spawn_mobs
                    && self.dimension == Dimension::OVERWORLD
                    && self
                        .special_spawners_may_pick(!peaceful && spawn_monsters && spawn_mobs) =>
            {
                server.plugin_manager.run_as_core_root(&server, tick);
            }
            _ => tick(),
        }
    }

    /// Whether a special spawner may pick a player in this tick (see each `may_pick`).
    fn special_spawners_may_pick(&self, spawn_enemies: bool) -> bool {
        self.phantom_spawner.may_pick(self, spawn_enemies)
            || self.patrol_spawner.may_pick(self, spawn_enemies)
            || self.cat_spawner.may_pick()
            || self.village_siege.may_pick(self, spawn_enemies)
            || self.wandering_trader_spawner.may_pick(self)
    }

    pub fn contains_any_liquid(&self, bounding_box: BoundingBox) -> bool {
        let min_x = bounding_box.min.x.floor() as i32;
        let max_x = bounding_box.max.x.ceil() as i32;
        let min_y = bounding_box.min.y.floor() as i32;
        let max_y = bounding_box.max.y.ceil() as i32;
        let min_z = bounding_box.min.z.floor() as i32;
        let max_z = bounding_box.max.z.ceil() as i32;

        for x in min_x..max_x {
            for y in min_y..max_y {
                for z in min_z..max_z {
                    let pos = BlockPos::new(x, y, z);
                    if self.get_fluid_and_fluid_state(&pos).0.id != Fluid::EMPTY.id {
                        return true;
                    }
                }
            }
        }

        false
    }

    // FlowingFluid.getFlow()
    pub fn get_fluid_velocity(
        &self,
        pos0: BlockPos,
        fluid0: &Fluid,
        state0: &FluidState,
    ) -> Vector3<f64> {
        let mut velo = Vector3::default();

        for dir in BlockDirection::horizontal() {
            let offset = dir.to_offset();
            let pos = pos0.offset(offset);

            let (neighbor_fluid, neighbor_state) = self.get_fluid_and_fluid_state(&pos);

            if neighbor_fluid.matches_type(fluid0) {
                let mut neighbor_height = neighbor_state.height;
                let mut amplitude = 0.0;

                if neighbor_height == 0.0 {
                    let state_id = self.get_block_state_id(&pos);
                    let block_id = state_id.to_block_id();
                    let block_state = state_id.to_state();

                    let blocks_movement = blocks_movement(block_state, block_id);

                    if !blocks_movement {
                        let down_pos = pos.down();
                        let (down_fluid, down_state) = self.get_fluid_and_fluid_state(&down_pos);

                        if down_fluid.matches_type(fluid0) {
                            neighbor_height = down_state.height;
                            if neighbor_height > 0.0 {
                                amplitude = f64::from(state0.height)
                                    - (f64::from(neighbor_height) - 0.888_888_9);
                            }
                        }
                    }
                } else if neighbor_height > 0.0 {
                    amplitude = f64::from(state0.height) - f64::from(neighbor_height);
                }

                if amplitude != 0.0 {
                    velo.x += f64::from(offset.x) * amplitude;
                    velo.z += f64::from(offset.z) * amplitude;
                }
            }
        }

        if state0.falling {
            for dir in BlockDirection::horizontal() {
                let pos = pos0.offset(dir.to_offset());

                if self.is_solid_face(fluid0.id, pos, dir.to_block_direction())
                    || self.is_solid_face(fluid0.id, pos.up(), dir.to_block_direction())
                {
                    if velo.length_squared() != 0.0 {
                        velo = velo.normalize();
                    }

                    velo.y -= 6.0;
                    break;
                }
            }
        }

        if velo.length_squared() == 0.0 {
            velo
        } else {
            velo.normalize()
        }
    }

    // FlowingFluid.isSolidFace()
    fn is_solid_face(&self, fluid0_id: u16, pos: BlockPos, direction: BlockDirection) -> bool {
        let id = self.get_block_state_id(&pos);

        let fluid = Fluid::from_state_id(id).unwrap_or(&Fluid::EMPTY);

        if Fluid::same_fluid_type(fluid.id, fluid0_id) {
            return false;
        }

        if direction == BlockDirection::Up {
            return true;
        }

        let block = Block::from_state_id(id);
        let state = BlockState::from_id(id);

        // Doesn't count blue ice or packed ice

        if block == &Block::ICE || block == &Block::FROSTED_ICE {
            return false;
        }

        state.is_side_solid(direction)
    }

    pub fn check_outline<F>(
        bounding_box: &BoundingBox,
        pos: BlockPos,
        state: &BlockState,
        use_outline_shape: bool,
        mut using_outline_shape: F,
    ) -> bool
    where
        F: FnMut(&BoundingBox),
    {
        if state.outline_shapes.is_empty() {
            // Apparently we need this for air and moving pistons

            return true;
        }

        let mut inside = false;
        'shapes: for shape in state.get_block_outline_shapes_at(&pos) {
            let outline_shape = shape.at_pos(pos);

            if outline_shape.intersects(bounding_box) {
                inside = true;

                if !use_outline_shape {
                    break 'shapes;
                }

                using_outline_shape(&outline_shape);
            }
        }

        inside
    }

    pub fn check_collision<F>(
        bounding_box: &BoundingBox,
        pos: BlockPos,
        state: &BlockState,
        use_collision_shape: bool,
        mut on_collision: F,
    ) -> bool
    where
        F: FnMut(&BoundingBox),
    {
        if state.is_air() || !state.is_solid() {
            return false;
        }

        let mut shapes = state
            .get_block_collision_shapes_at(&pos)
            .map(|shape| shape.at_pos(pos));

        if use_collision_shape {
            let mut collided = false;
            for collision_shape in shapes {
                if collision_shape.intersects(bounding_box) {
                    collided = true;
                    // Convert to BB and trigger the callback
                    on_collision(&collision_shape);
                }
            }
            collided
        } else {
            shapes.any(|s| s.intersects(bounding_box))
        }
    }

    // For adjusting movement
    pub fn get_block_collisions(
        &self,
        bounding_box: BoundingBox,
        entity: &dyn EntityBase,
    ) -> (Vec<BoundingBox>, Vec<(usize, BlockPos)>) {
        let mut collisions = Vec::new();
        let mut positions = Vec::new();
        self.get_block_collisions_into(bounding_box, entity, &mut collisions, &mut positions);
        (collisions, positions)
    }

    /// [`Self::get_block_collisions`] into `collisions` and `positions`, which must be empty
    /// (the positions hold end indices into `collisions`).
    pub(crate) fn get_block_collisions_into(
        &self,
        bounding_box: BoundingBox,
        entity: &dyn EntityBase,
        collisions: &mut Vec<BoundingBox>,
        positions: &mut Vec<(usize, BlockPos)>,
    ) {
        debug_assert!(
            collisions.is_empty() && positions.is_empty(),
            "collision scan buffers must start empty"
        );
        #[cfg(test)]
        let _probe = probe::span("mv.get_block_collisions");
        let min = BlockPos::floored_v(bounding_box.min.add_raw(0.0, -0.50001, 0.0));
        let max = bounding_box.max_block_pos();
        let pos_iter = BlockPos::iterate(min, max);
        let ignored = entity.ignored_block_collisions();
        // Nothing in this scan changes a block, so one read of the box holds for all of it.
        let blocks = block_box::BoxReader::new(self, min, max);

        for pos in pos_iter {
            if ignored.is_some_and(|(below, slope)| pos == below || slope == Some(pos)) {
                continue;
            }
            let state = BlockState::from_id(blocks.state_id(&pos));

            if state.is_air() {
                continue;
            }

            let block = Block::from_state_id(state.id);
            let mut collided = false;

            if block == &Block::POWDER_SNOW {
                if let Some(shape) =
                    crate::block::blocks::powder_snow::collision_shape_for_entity(entity, &pos)
                {
                    let shape = shape.at_pos(pos);
                    if shape.intersects(&bounding_box) {
                        collided = true;
                        collisions.push(shape);
                    }
                }
            } else if block == &Block::SCAFFOLDING {
                let base = entity.get_entity();
                for shape in crate::block::blocks::scaffolding::collision_shapes_for(
                    state.id,
                    &pos,
                    base.pos.load().y,
                    base.is_sneaking(),
                ) {
                    let shape = shape.at_pos(pos);
                    if shape.intersects(&bounding_box) {
                        collided = true;
                        collisions.push(shape);
                    }
                }
            } else if block == &Block::LAVA || block == &Block::WATER {
                if let Some(shape) =
                    Self::liquid_collision_shape_for_entity(entity, self, &pos, state.id)
                {
                    let shape = shape.at_pos(pos);
                    if shape.intersects(&bounding_box) {
                        collided = true;
                        collisions.push(shape);
                    }
                }
            } else {
                for shape in state.get_block_collision_shapes_at(&pos) {
                    let shape = shape.at_pos(pos);
                    if shape.intersects(&bounding_box) {
                        collided = true;
                        collisions.push(shape);
                    }
                }
            }

            if collided {
                positions.push((collisions.len(), pos));
            }
        }
        for (pos, shapes) in PistonBlockEntity::collisions_in(self, &bounding_box) {
            collisions.extend(shapes);
            positions.push((collisions.len(), pos));
        }
    }

    fn liquid_collision_shape_for_entity(
        entity: &dyn EntityBase,
        world: &Self,
        position: &BlockPos,
        state_id: BlockStateId,
    ) -> Option<BoundingBox> {
        if pumpkin_data::block_properties::WaterLikeProperties::from_state_id(state_id).level != 0 {
            return None;
        }
        let mob = entity.get_mob()?;
        let shape = mob.liquid_collision_shape()?;
        let fluid = pumpkin_data::fluid::Fluid::from_state_id(state_id)?;
        (entity.get_entity().is_above_shape(&shape, position)
            && mob.can_stand_on_fluid(fluid)
            && !world.get_fluid(&position.up()).matches_type(fluid))
        .then_some(shape)
    }

    /// Vanilla `findFreePosition`: the point in `allowed_centers` closest to `preferred_center`
    /// where a box of `size` touches no block inside the world border.
    pub fn find_free_position(
        &self,
        source: &dyn EntityBase,
        allowed_centers: &BoundingBox,
        preferred_center: Vector3<f64>,
        size: Vector3<f64>,
    ) -> Option<Vector3<f64>> {
        let (collisions, _) =
            self.get_block_collisions(allowed_centers.expand(size.x, size.y, size.z), source);
        let mut free_spots = vec![*allowed_centers];
        {
            let border = self
                .worldborder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for shape in collisions {
                if !border.contains(shape.min.x, shape.min.z)
                    || !border.contains(shape.max.x - 1.0E-5, shape.max.z - 1.0E-5)
                {
                    continue;
                }
                let blocked = shape.expand(size.x / 2.0, size.y / 2.0, size.z / 2.0);
                free_spots = free_spots
                    .iter()
                    .flat_map(|spot| spot.subtract(&blocked))
                    .collect();
            }
        }
        free_spots
            .iter()
            .map(|spot| spot.closest_point_to(preferred_center))
            .min_by(|a, b| {
                (*a - preferred_center)
                    .length_squared()
                    .total_cmp(&(*b - preferred_center).length_squared())
            })
    }

    pub fn is_space_empty(&self, bounding_box: BoundingBox) -> bool {
        let min = bounding_box.min_block_pos();
        let max = bounding_box.max_block_pos();

        for pos in BlockPos::iterate(min, max) {
            let state = self.get_block_state(&pos);
            let collided = Self::check_collision(&bounding_box, pos, state, false, |_| ());

            if collided {
                return false;
            }
        }
        true
    }

    /// Vanilla `CollisionGetter.noBlockCollision` for `bounding_box`.
    pub fn no_block_collision(&self, bounding_box: BoundingBox) -> bool {
        // Vanilla scans one block past the box so shapes that overhang their block are found.
        let min = bounding_box
            .min_block_pos()
            .offset(Vector3::new(-1, -1, -1));
        let max = bounding_box.max_block_pos().offset(Vector3::new(1, 1, 1));
        BlockPos::iterate(min, max).all(|position| {
            self.get_block_state(&position)
                .get_block_collision_shapes_at(&position)
                .all(|shape| !shape.at_pos(position).intersects(&bounding_box))
        }) && PistonBlockEntity::collisions_in(self, &bounding_box).is_empty()
    }

    /// Vanilla `noBlockCollision(entity, box)`: [`Self::no_block_collision`] with the shapes the
    /// blocks have for `entity` (scaffolding, powder snow, fluids it walks on).
    pub fn no_block_collision_for(
        &self,
        entity: &dyn EntityBase,
        bounding_box: BoundingBox,
    ) -> bool {
        let min = bounding_box
            .min_block_pos()
            .offset(Vector3::new(-1, -1, -1));
        let max = bounding_box.max_block_pos().offset(Vector3::new(1, 1, 1));
        let base = entity.get_entity();
        BlockPos::iterate(min, max).all(|position| {
            let state = self.get_block_state(&position);
            let block = Block::from_state_id(state.id);
            let shapes: Vec<BoundingBox> = if block == &Block::SCAFFOLDING {
                crate::block::blocks::scaffolding::collision_shapes_for(
                    state.id,
                    &position,
                    base.pos.load().y,
                    base.is_sneaking(),
                )
            } else if block == &Block::POWDER_SNOW {
                crate::block::blocks::powder_snow::collision_shape_for_entity(entity, &position)
                    .into_iter()
                    .collect()
            } else if block == &Block::LAVA || block == &Block::WATER {
                Self::liquid_collision_shape_for_entity(entity, self, &position, state.id)
                    .into_iter()
                    .collect()
            } else {
                state.get_block_collision_shapes_at(&position).collect()
            };
            shapes
                .iter()
                .all(|shape| !shape.at_pos(position).intersects(&bounding_box))
        }) && PistonBlockEntity::collisions_in(self, &bounding_box).is_empty()
    }

    /// No other entity that blocks building overlaps `entity`, ignoring its own vehicle group.
    pub fn is_unobstructed(&self, entity: &Entity) -> bool {
        let bounds = entity.bounding_box.load();
        let root_vehicle = entity.root_vehicle_id();
        let unobstructed = |other: &dyn EntityBase| {
            let other = other.get_entity();
            !other.is_alive() || !other.blocks_building || other.root_vehicle_id() == root_vehicle
        };
        self.get_entities_at_box(&bounds)
            .iter()
            .all(|other| unobstructed(other.as_ref()))
            && self
                .get_players_at_box(&bounds)
                .iter()
                .all(|player| player.is_spectator() || unobstructed(player.as_ref()))
    }

    /// A living, non-spectator player is within `range` of `pos`; a negative range matches any.
    pub fn has_nearby_alive_player(&self, pos: Vector3<f64>, range: f64) -> bool {
        self.players.load().iter().any(|player| {
            !player.is_spectator()
                && player.get_entity().is_alive()
                && (range < 0.0
                    || player.get_entity().pos.load().squared_distance_to_vec(&pos) < range * range)
        })
    }

    pub fn no_collision(&self, source: &dyn EntityBase, bounding_box: BoundingBox) -> bool {
        self.is_space_empty(bounding_box)
            && self.no_entity_collision(Some(source), bounding_box)
            && self.no_border_collision(source, bounding_box)
    }

    pub fn no_entity_collision(
        &self,
        source: Option<&dyn EntityBase>,
        bounding_box: BoundingBox,
    ) -> bool {
        let average_size = ((bounding_box.max.x - bounding_box.min.x)
            + (bounding_box.max.y - bounding_box.min.y)
            + (bounding_box.max.z - bounding_box.min.z))
            / 3.0;
        if average_size < 1.0E-7 {
            return true;
        }

        let area = bounding_box.expand_all(1.0E-7);
        !self.get_all_at_box(&area).iter().any(|entity| {
            let other = entity.get_entity();
            !entity.is_spectator()
                && source.is_none_or(|source| other.entity_id != source.get_entity().entity_id)
                && entity.is_collidable(source)
                && source
                    .is_none_or(|source| !source.get_entity().is_passenger_of_same_vehicle(other))
        })
    }

    pub fn no_border_collision(&self, source: &dyn EntityBase, bounding_box: BoundingBox) -> bool {
        let border = self
            .worldborder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !border.is_inside_close_to_border(source.get_entity(), &bounding_box)
            || border.collision_shape_contains(&bounding_box)
    }

    /// Vanilla's `BlockView.getDismountHeight()`.
    /// Returns the Y surface height for dismounting at the given block position,
    /// or `f64::NEG_INFINITY` if no valid surface exists.
    pub fn get_dismount_height(&self, pos: &BlockPos) -> f64 {
        let state = self.get_block_state(pos);
        let max_y = state
            .get_block_collision_shapes_at(pos)
            .map(|s| s.max.y)
            .fold(f64::NEG_INFINITY, f64::max);
        if max_y != f64::NEG_INFINITY {
            return max_y;
        }
        // No collision at pos — check block below
        let below = BlockPos(Vector3::new(pos.0.x, pos.0.y - 1, pos.0.z));
        let below_state = self.get_block_state(&below);
        let below_max_y = below_state
            .get_block_collision_shapes_at(&below)
            .map(|s| s.max.y)
            .fold(f64::NEG_INFINITY, f64::max);
        if below_max_y >= 1.0 {
            below_max_y - 1.0
        } else {
            f64::NEG_INFINITY
        }
    }

    pub fn tick_spawning_chunk(
        self: &Arc<Self>,
        chunk_pos: Vector2<i32>,
        chunk: &Arc<ChunkData>,
        spawn_list: &Vec<&'static MobCategory>,
        spawn_state: &Arc<SpawnState>,
    ) {
        if spawn_list.is_empty() {
            return;
        }
        // TODO this.level.canSpawnEntitiesInChunk(chunkPos)
        spawn_for_chunk(
            self,
            chunk_pos,
            chunk,
            spawn_state,
            spawn_list,
            self.is_thundering(),
        );
    }

    fn tick_chunk_weather(self: &Arc<Self>, chunk_pos: Vector2<i32>, random_tick_speed: i64) {
        if !self.level.is_chunk_loaded(&chunk_pos) {
            return;
        }
        let mut rand_gen = rng();
        if self.is_raining() && self.is_thundering() && rand_gen.random_range(0..100_000) == 0 {
            self.tick_thunder(chunk_pos);
        }
        let samples = random_tick_speed.max(0);
        let min_x = chunk_pos.x << 4;
        let min_z = chunk_pos.y << 4;
        for _ in 0..samples {
            if rand_gen.random_range(0..48) == 0 {
                let rand_val = rand_gen.random::<i32>() >> 2;
                let random_pos =
                    BlockPos::new(min_x + (rand_val & 15), 0, min_z + ((rand_val >> 8) & 15));
                self.tick_precipitation(random_pos);
            }
        }
    }

    pub fn tick_precipitation(self: &Arc<Self>, pos: BlockPos) {
        let top_pos = BlockPos::new(
            pos.0.x,
            self.get_heightmap_height(MotionBlocking, pos.0.x, pos.0.z) + 1,
            pos.0.z,
        );
        let below_pos = top_pos.down();
        let biome = self.get_biome(&top_pos);

        if self.should_freeze_at(biome, &below_pos) {
            self.form_block(
                &below_pos,
                Block::ICE.default_state.id,
                BlockFlags::NOTIFY_ALL,
            );
        }

        if !self.is_raining() {
            return;
        }

        let max_snow_height = self
            .level_info
            .load()
            .game_rules
            .max_snow_accumulation_height;
        if max_snow_height > 0 && self.should_snow_at(biome, &top_pos) {
            let (top_block, top_state_id) = self.get_block_and_state_id(&top_pos);
            let next_snow_state = if top_block == &Block::SNOW {
                let mut props =
                    pumpkin_data::block_properties::SnowLikeProperties::from_state_id(top_state_id);
                let cap = max_snow_height.min(8) as u8;
                (props.layers < cap).then(|| {
                    props.layers += 1;
                    props.to_state_id(&Block::SNOW)
                })
            } else {
                Some(Block::SNOW.default_state.id)
            };
            if let Some(new_state_id) = next_snow_state {
                if top_block == &Block::SNOW {
                    crate::block::push_entities_up(self, top_state_id, new_state_id, &top_pos);
                }
                self.form_block(&top_pos, new_state_id, BlockFlags::NOTIFY_ALL);
            }
        }

        let below_biome = self.get_biome(&below_pos);
        if below_biome.weather.has_precipitation() {
            let is_rain = below_biome.weather.warm_enough_to_rain(
                below_pos.0.x,
                below_pos.0.y,
                below_pos.0.z,
                self.sea_level,
            );
            let (below_block, below_state_id) = self.get_block_and_state_id(&below_pos);
            if matches!(
                below_block.id,
                pumpkin_data::BlockId::CAULDRON
                    | pumpkin_data::BlockId::WATER_CAULDRON
                    | pumpkin_data::BlockId::POWDER_SNOW_CAULDRON
            ) {
                crate::block::blocks::cauldron::CauldronBlock::handle_precipitation(
                    self,
                    &below_pos,
                    below_block.id,
                    below_state_id,
                    is_rain,
                );
            }
        }
    }

    fn should_freeze_at(&self, biome: &pumpkin_data::biome::Biome, pos: &BlockPos) -> bool {
        if biome
            .weather
            .warm_enough_to_rain(pos.0.x, pos.0.y, pos.0.z, self.sea_level)
        {
            return false;
        }
        let max_y = self.dimension.min_y + self.dimension.height;
        if pos.0.y < self.dimension.min_y || pos.0.y >= max_y {
            return false;
        }
        if self.get_block_light_level(pos).unwrap_or(0) >= 10 {
            return false;
        }
        if self.get_block_state_id(pos) != Block::WATER.default_state.id {
            return false;
        }
        let is_water = |neighbor: BlockPos| {
            !self.level.is_chunk_loaded(&neighbor.chunk_position())
                || pumpkin_data::tag::Taggable::has_tag(
                    self.get_fluid(&neighbor),
                    &pumpkin_data::tag::Fluid::MINECRAFT_WATER,
                )
        };
        !(is_water(pos.west())
            && is_water(pos.east())
            && is_water(pos.north())
            && is_water(pos.south()))
    }

    fn should_snow_at(&self, biome: &pumpkin_data::biome::Biome, pos: &BlockPos) -> bool {
        if !biome.weather.has_precipitation()
            || biome
                .weather
                .warm_enough_to_rain(pos.0.x, pos.0.y, pos.0.z, self.sea_level)
        {
            return false;
        }
        let max_y = self.dimension.min_y + self.dimension.height;
        if pos.0.y < self.dimension.min_y || pos.0.y >= max_y {
            return false;
        }
        if self.get_block_light_level(pos).unwrap_or(0) >= 10 {
            return false;
        }
        let (block, state) = self.get_block_and_state(pos);
        (state.is_air() || block == &Block::SNOW)
            && crate::block::blocks::snow::can_place_at(self, pos)
    }

    fn tick_thunder(self: &Arc<Self>, chunk_pos: Vector2<i32>) {
        let rand_value = rng().random::<i32>() >> 2;
        let random_pos = BlockPos(Vector3::new(
            (chunk_pos.x << 4) + (rand_value & 15),
            (rand_value >> 16) & 15,
            (chunk_pos.y << 4) + ((rand_value >> 8) & 15),
        ));
        let pos = self.find_lightning_target_around(random_pos);
        if !self.is_raining_at(&pos) {
            return;
        }
        let difficulty = crate::entity::mob::equipment::RegionalDifficulty::at(self, pos.to_f64());
        let is_trap = self.level_info.load().game_rules.spawn_mobs
            && rng().random::<f64>() < f64::from(difficulty.effective_difficulty) * 0.01
            && !pumpkin_data::tag::Taggable::has_tag(
                self.get_block(&pos.down()),
                &pumpkin_data::tag::Block::MINECRAFT_LIGHTNING_RODS,
            );
        if is_trap {
            let horse = crate::entity::r#type::from_type(
                &EntityType::SKELETON_HORSE,
                Vector3::new(f64::from(pos.0.x), f64::from(pos.0.y), f64::from(pos.0.z)),
                self,
                uuid::Uuid::new_v4(),
            );
            if let Some(skeleton_horse) =
                horse
                    .cast_any()
                    .downcast_ref::<crate::entity::passive::skeleton_horse::SkeletonHorseEntity>()
            {
                skeleton_horse.set_trap(true);
                crate::entity::ageable::AgeableMob::set_age(skeleton_horse, 0);
            }
            self.spawn_entity_for(horse, CreatureSpawnReason::Lightning);
        }
        let bolt = crate::entity::r#type::from_type(
            &EntityType::LIGHTNING_BOLT,
            pos.to_f64(),
            self,
            uuid::Uuid::new_v4(),
        );
        if let Some(lightning) = bolt
            .cast_any()
            .downcast_ref::<crate::entity::lightning::LightningBoltEntity>()
        {
            lightning.set_visual_only(is_trap);
        }
        self.spawn_entity(bolt);
    }

    fn find_lightning_target_around(&self, pos: BlockPos) -> BlockPos {
        let mut center = BlockPos(Vector3::new(
            pos.0.x,
            self.get_heightmap_height(MotionBlocking, pos.0.x, pos.0.z) + 1,
            pos.0.z,
        ));
        if let Some(rod) = self.find_lightning_rod(center) {
            return rod;
        }
        let max_y = self.dimension.min_y + self.dimension.height - 1;
        let search = BoundingBox::new(
            Vector3::new(
                f64::from(center.0.x),
                f64::from(center.0.y),
                f64::from(center.0.z),
            ),
            Vector3::new(
                f64::from(center.0.x + 1),
                f64::from(max_y + 2),
                f64::from(center.0.z + 1),
            ),
        )
        .expand(3.0, 3.0, 3.0);
        // `getEntitiesOfClass(LivingEntity.class, search, alive && canSeeSky)`: one section walk
        // with the players among the other entities, so the random index picks the same one.
        let mut targets: Vec<BlockPos> = self
            .get_all_at_box(&search)
            .iter()
            .filter_map(|entity| entity.get_living_entity().map(|_| entity.get_entity()))
            .filter(|entity| entity.is_alive() && self.can_see_sky(&entity.block_pos.load()))
            .map(|entity| entity.block_pos.load())
            .collect();
        if !targets.is_empty() {
            return targets.swap_remove(rng().random_range(0..targets.len()));
        }
        if center.0.y == self.dimension.min_y - 1 {
            center = center.up_height(2);
        }
        center
    }

    pub fn sections_to_village(&self, section: SectionPos) -> i32 {
        self.portal_poi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sections_to_village(section)
    }

    pub fn is_close_to_village(&self, pos: &BlockPos, section_distance: i32) -> bool {
        section_distance <= PoiStorage::MAX_VILLAGE_DISTANCE
            && self.sections_to_village(SectionPos::of(pos)) <= section_distance
    }

    pub fn is_village(&self, pos: &BlockPos) -> bool {
        self.is_close_to_village(pos, 1)
    }

    fn find_lightning_rod(&self, center: BlockPos) -> Option<BlockPos> {
        let (rod, _) = self
            .portal_poi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .find_closest_where(center, LIGHTNING_ROD_SEARCH_RADIUS, |poi_type, rod_pos| {
                PoiType::from_name(poi_type) == Some(PoiType::LightningRod)
                    && rod_pos.squared_distance(&center)
                        <= LIGHTNING_ROD_SEARCH_RADIUS * LIGHTNING_ROD_SEARCH_RADIUS
                    && rod_pos.0.y
                        == self.get_heightmap_height(WorldSurface, rod_pos.0.x, rod_pos.0.z)
            })?;
        Some(rod.up())
    }

    /// The game time mechanics read: the region's time `rt` for code of one of this world's
    /// regions (FINAL §3.8), else the world's age.
    pub fn get_world_age(&self) -> i64 {
        // S10: a chain's time context counts too (FINAL §3.9.3 step 3).
        if self.regions.get().is_some()
            && let Some(rt) =
                crate::server::regions::region::with_time_region_in(self.instance_id, |region| {
                    region.map(crate::server::regions::region::Region::game_time)
                })
        {
            return rt;
        }
        self.level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .world_age
    }

    /// Vanilla `MinecraftServer.forceGameTimeSynchronization`.
    ///
    /// Broadcasts current overworld `getGameTime()` with an empty clock map.
    /// Must run before [`crate::world::time::LevelTime::tick`]: the client
    /// already advanced to this number in `ClientLevel.tickTime()`. Sending the
    /// post-increment value, or a clock snapshot, makes `getGameTime()` hold
    /// for two client ticks, so `Entity.limitPistonMovement` does not reset
    /// `pistonDeltas` and clips the second honey/piston step at ±0.51.
    pub fn force_game_time_synchronization(&self, server: &Server) {
        let level_time = self
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        level_time.send_game_time_sync(server);
    }

    pub fn get_time_of_day(&self) -> i64 {
        self.level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .time_of_day
    }

    pub fn set_time_of_day(&self, time: i64) {
        let level_time = {
            let mut guard = self
                .level_time
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.set_time(time);
            guard.clone()
        };
        level_time.send_time(self);
    }

    pub fn is_raining(&self) -> bool {
        self.weather
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .raining
    }

    pub fn is_raining_at(&self, pos: &BlockPos) -> bool {
        if !self.is_raining() {
            return false;
        }
        if self.get_heightmap_height(MotionBlocking, pos.0.x, pos.0.z) + 1 > pos.0.y {
            return false;
        }
        self.can_see_sky(pos)
            && self
                .get_biome(pos)
                .weather
                .is_rain_at(pos.0.x, pos.0.y, pos.0.z, self.sea_level)
    }

    pub fn has_precipitation_at(&self, pos: &BlockPos) -> bool {
        if !self.is_raining() {
            return false;
        }
        if self.get_heightmap_height(MotionBlocking, pos.0.x, pos.0.z) + 1 > pos.0.y {
            return false;
        }
        self.can_see_sky(pos) && self.get_biome(pos).weather.has_precipitation()
    }

    /// Block check matches vanilla `ServerGamePacketListenerImpl.noBlocksAround` (inflated by
    /// `0.0625`, expanded `0.55` downward). The entity scan below the subject's feet stands in
    /// for vanilla's server-side `verticalCollisionBelow` on collidable entities (boats, shulkers,
    /// happy ghasts).
    #[must_use]
    pub fn no_blocks_around(&self, subject: &dyn EntityBase, bb: BoundingBox) -> bool {
        let inflated = bb.expand_all(0.0625);
        let check_box = BoundingBox::new(
            Vector3::new(inflated.min.x, inflated.min.y - 0.55, inflated.min.z),
            inflated.max,
        );
        let min = BlockPos::floored_v(check_box.min);
        let max = BlockPos::floored_v(check_box.max);
        if !self.has_chunks_at(min.0.x, min.0.z, max.0.x, max.0.z) {
            return false;
        }
        for pos in BlockPos::iterate(min, max) {
            if !self.get_block_state(&pos).is_air() {
                return false;
            }
        }
        let support_top = bb.min.y + 0.0625;
        let support_box = BoundingBox::new(
            Vector3::new(bb.min.x, check_box.min.y, bb.min.z),
            Vector3::new(bb.max.x, support_top, bb.max.z),
        );
        let subject_id = subject.get_entity().entity_id;
        for other in self
            .entity_index
            .query_unordered(self.entities.load_full(), support_box)
        {
            if other.get_entity().entity_id != subject_id && other.is_collidable(Some(subject)) {
                let other_bb = other.get_entity().bounding_box.load();
                if other_bb.max.y <= support_top && other_bb.intersects(&support_box) {
                    return false;
                }
            }
        }
        true
    }

    pub fn set_raining(&self, raining: bool) {
        if let Some(server) = self.server.upgrade() {
            let world_arc = server.get_world_from_dimension(&self.dimension);
            let mut event =
                crate::plugin::api::events::world::weather_change::WeatherChangeEvent::new(
                    world_arc, raining,
                );
            event = server.plugin_manager.fire_blocking(&server, event);
            if event.cancelled {
                return;
            }
        }
        let mut weather = self
            .weather
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if weather.raining != raining {
            let thunder = weather.thundering;
            let packet = weather.set_weather_parameters(0, 0, raining, thunder);
            drop(weather);
            if let Some(packet) = packet {
                self.broadcast_weather_packet(&packet);
            }
        }
    }

    pub fn is_thundering(&self) -> bool {
        self.weather
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .thundering
    }

    fn can_have_weather(&self) -> bool {
        self.dimension.has_skylight
            && !self.dimension.has_ceiling
            && self.dimension != Dimension::THE_END
    }

    /// Thunder only counts while it rains, in a dimension that has weather.
    pub fn is_thunderstorm(&self) -> bool {
        self.can_have_weather() && self.is_raining() && self.is_thundering()
    }

    pub fn set_thundering(&self, thundering: bool) {
        if let Some(server) = self.server.upgrade() {
            let world_arc = server.get_world_from_dimension(&self.dimension);
            let mut event =
                crate::plugin::api::events::world::weather_change::ThunderChangeEvent::new(
                    world_arc, thundering,
                );
            event = server.plugin_manager.fire_blocking(&server, event);
            if event.cancelled {
                return;
            }
        }
        let mut weather = self
            .weather
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if weather.thundering != thundering {
            let raining = weather.raining;
            let packet = weather.set_weather_parameters(0, 0, raining, thundering);
            drop(weather);
            if let Some(packet) = packet {
                self.broadcast_weather_packet(&packet);
            }
        }
    }

    /// Gets the y position of the first non air block from the top down
    pub fn get_top_block(&self, position: Vector2<i32>) -> i32 {
        let chunk_pos = Vector2::new(position.x >> 4, position.y >> 4);
        let relative_x = (position.x & 15) as usize;
        let relative_z = (position.y & 15) as usize;

        self.level
            .read_chunk_sync(&chunk_pos, |chunk| {
                let height = chunk
                    .heightmap
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(
                        ChunkHeightmapType::WorldSurface,
                        position.x,
                        position.y,
                        self.dimension.min_y,
                    );

                if height >= self.dimension.min_y {
                    return height;
                }

                for y in (self.dimension.min_y..self.dimension.min_y + self.dimension.height).rev()
                {
                    if let Some(block_id) = chunk
                        .section
                        .get_block_absolute_y(relative_x, y, relative_z)
                        && !is_air(block_id)
                    {
                        return y;
                    }
                }
                self.dimension.min_y
            })
            .unwrap_or(self.dimension.min_y)
    }

    pub fn get_heightmap_height(&self, height_map: ChunkHeightmapType, x: i32, z: i32) -> i32 {
        let chunk_pos = Vector2::new(x >> 4, z >> 4);
        self.level
            .read_chunk_sync(&chunk_pos, |chunk| {
                chunk
                    .heightmap
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(height_map, x, z, self.min_y)
            })
            .unwrap_or(self.min_y)
    }

    #[allow(clippy::too_many_lines)]
    pub async fn spawn_bedrock_player(
        &self,
        base_config: &BasicConfiguration,
        player: Arc<Player>,
        server: &Arc<Server>,
    ) {
        static CREATIVE_CONTENT: std::sync::OnceLock<(
            Vec<CreativeGroupInfoPayload>,
            Vec<CreativeItemEntryPayload>,
        )> = std::sync::OnceLock::new();

        let level_info = server.level_info.load();
        let (rain_level, lightning_level) = {
            let weather = self
                .weather
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (weather.rain_level, weather.thunder_level)
        };
        let runtime_id = player.entity_id() as u64;
        let (position, yaw, pitch) = if player.has_played_before.load(Ordering::Relaxed) {
            let position = player.position();
            let yaw = player.get_entity().yaw.load(); //info.spawn_angle;
            let pitch = player.get_entity().pitch.load();

            (position, yaw, pitch)
        } else {
            let position = self.find_player_spawn(level_info.spawn_block()).await;
            (position, level_info.spawn_yaw, level_info.spawn_pitch)
        };
        let spawn = Self::fire_spawn_location(server, &player, (position, yaw, pitch)).await;
        let elsewhere = spawn.world.uuid != self.uuid;
        let (position, yaw, pitch) = if elsewhere {
            (position, yaw, pitch)
        } else {
            (spawn.spawn_pos, spawn.yaw, spawn.pitch)
        };

        // Keep the server-side transform aligned with the StartGame position. In
        // particular, this ensures an early disconnect persists the real spawn.
        player.living_entity.entity.set_pos(position);
        player.living_entity.entity.set_rotation(yaw, pitch);
        player.living_entity.entity.last_pos.store(position);

        // Todo make the data less spread
        let level_settings = LevelSettings {
            seed: self.level.seed.0,
            spawn_biome_type: 0,
            custom_biome_name: String::new(),
            dimension: VarInt(0),
            generator_type: VarInt(1),
            world_gamemode: server
                .defaultgamemode
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .gamemode
                .into(),
            hardcore: base_config.hardcore,
            difficulty: VarInt(level_info.difficulty as i32),
            spawn_position: BlockPos::new(
                level_info.spawn_x,
                level_info.spawn_y,
                level_info.spawn_z,
            ),
            has_achievements_disabled: false,
            editor_world_type: VarInt(0),
            is_created_in_editor: false,
            is_exported_from_editor: false,
            editor_level_migration_version: 0,
            day_cycle_stop_time: VarInt(-1),
            education_edition_offer: VarUInt(0),
            has_education_features_enabled: false,
            education_product_id: String::new(),
            rain_level,
            lightning_level,
            has_confirmed_platform_locked_content: false,
            was_multiplayer_intended: true,
            was_lan_broadcasting_intended: true,
            xbox_live_broadcast_setting: GamePublishSetting::Public,
            platform_broadcast_setting: GamePublishSetting::Public,
            commands_enabled: level_info.allow_commands,
            is_texture_packs_required: false,
            rule_data: Vec::new(),
            experiments: Experiments {
                toggles: Vec::new(),
                experiments_ever_toggled: false,
            },
            bonus_chest: false,
            has_start_with_map_enabled: false,
            // TODO Bedrock permission level are different
            permission_level: 2,
            server_simulation_distance: server
                .advanced_config
                .networking
                .bedrock
                .simulation_distance
                .get()
                .into(),
            has_locked_behavior_pack: false,
            has_locked_resource_pack: false,
            is_from_locked_world_template: false,
            is_using_msa_gamertags_only: false,
            is_from_world_template: false,
            is_world_template_option_locked: false,
            is_only_spawning_v1_villagers: false,
            is_disabling_personas: false,
            is_disabling_custom_skins: false,
            emote_chat_muted: false,
            game_version: CURRENT_BEDROCK_MC_VERSION.into(),
            limited_world_width: 0,
            limited_world_height: 0,
            new_nether: true,
            edu_shared_uri_button_name: String::new(),
            edu_shared_uri_link_uri: String::new(),
            override_force_experimental_gameplay_has_value: false,
            chat_restriction_level: 0,
            disable_player_interactions: false,
            server_editor_connection_policy: VarInt(0),
            allow_anonymous_block_drops_in_editor_worlds: false,
        };
        drop(level_info);

        let Some(client) = player.client.bedrock() else {
            return;
        };

        let start_game = CStartGame {
            entity_id: VarLong(runtime_id as _),
            runtime_entity_id: VarULong(runtime_id),
            player_gamemode: player.gamemode.load().into(),
            // Bedrock represents the local player at eye height; Pumpkin stores feet position.
            position: Vector3::new(
                position.x as f32,
                position.y as f32 + player.get_entity().entity_type.eye_height,
                position.z as f32,
            ),
            pitch,
            yaw,
            level_settings,
            level_id: String::new(),
            level_name: "Luxurious world".to_string(),
            premium_world_template_id: String::new(),
            is_trial: false,
            // Vanilla rewind window so a tick-tagged `SetActorMotion` can replay a jump
            rewind_history_size: VarInt(40),
            server_authoritative_block_breaking: true,
            current_level_time: self.get_world_age() as _,
            enchantment_seed: VarInt(0),
            block_properties: Vec::new(),
            // TODO Make this unique
            multiplayer_correlation_id: Uuid::default().to_string(),
            enable_itemstack_net_manager: true,
            server_version: "Luxurious Rust Server".to_string(),
            compound_id: 10,
            compound_len: VarUInt(0),
            compound_end: 0,
            block_registry_checksum: 0,
            world_template_id: Uuid::nil(),
            enable_clientside_generation: false,
            blocknetwork_ids_are_hashed: true,
            server_auth_sounds: true,
            server_join_information: None,
            telemetry: ServerTelemetryData {
                server_id: String::new(),
                scenario_id: String::new(),
                world_id: String::new(),
                owner_id: String::new(),
            },
        };
        client.send_packet(&CJigsawStructureData).await;
        client.send_packet(&CVoxelShapes).await;
        if let Ok(data) = client.serialize_packet(&start_game) {
            client.send_game_packet(data).await;
        }

        if let Ok(data) = client.serialize_packet(&CBiomeDefinitionList) {
            client.send_game_packet(data).await;
        }

        let item_registry = CItemRegistry {
            items: BedrockItem::ALL_BEDROCK_ITEMS
                .iter()
                .map(|b| ItemData {
                    item_name: b.registry_key.into(),
                    item_id: b.id,
                    is_component_based: b.component_based,
                    item_version: VarInt::from(match b.version {
                        BedrockItemVersion::Legacy => 0,
                        BedrockItemVersion::DataDriven => 1,
                        BedrockItemVersion::None => 2,
                    }),
                    component_data: b.definition_components.into(),
                })
                .collect::<Vec<_>>(),
        };
        if let Ok(data) = client.serialize_packet(&item_registry) {
            client.send_game_packet(data).await;
        }

        let (groups, entries) = CREATIVE_CONTENT.get_or_init(|| {
            let groups = pumpkin_data::bedrock_creative::CREATIVE_GROUPS
                .iter()
                .map(|g| {
                    let creative_category = match g.category {
                        1 => CreativeCategory::Construction,
                        2 => CreativeCategory::Nature,
                        3 => CreativeCategory::Equipment,
                        4 => CreativeCategory::Items,
                        5 => CreativeCategory::ItemCommandOnly,
                        _ => CreativeCategory::Undefined,
                    };
                    let icon_item = if g.icon_item_id != 0 {
                        NetworkItemDescriptor {
                            id: VarInt::from(g.icon_item_id),
                            stack_size: 1,
                            aux_value: VarUInt(g.icon_item_aux_value),
                            block_runtime_id: VarInt(0),
                            nbt_data: pumpkin_nbt::Nbt::default(),
                            place_on_blocks: Vec::new(),
                            destroy_blocks: Vec::new(),
                            shield_blocking_tick: 0,
                        }
                    } else {
                        NetworkItemDescriptor::default()
                    };

                    CreativeGroupInfoPayload {
                        creative_category,
                        name: g.name.to_string(),
                        group_icon_item: icon_item,
                    }
                })
                .collect::<Vec<_>>();

            let entries = pumpkin_data::bedrock_creative::CREATIVE_ENTRIES
                .iter()
                .enumerate()
                .map(|(i, e)| CreativeItemEntryPayload {
                    id: VarUInt((i + 1) as u32),
                    item: NetworkItemDescriptor {
                        id: VarInt::from(e.item_id),
                        stack_size: 1,
                        aux_value: VarUInt(e.item_aux_value),
                        block_runtime_id: VarInt(0),
                        nbt_data: pumpkin_nbt::Nbt::default(),
                        place_on_blocks: Vec::new(),
                        destroy_blocks: Vec::new(),
                        shield_blocking_tick: 0,
                    },
                    group_index: VarUInt(e.group_index),
                })
                .collect::<Vec<_>>();

            (groups, entries)
        });
        let creative_content = CCreativeContent { groups, entries };
        if let Ok(data) = client.serialize_packet(&creative_content) {
            client.send_game_packet(data).await;
        }

        let crafting_data = pumpkin_protocol::bedrock::client::CCraftingData {
            recipes: crate::net::bedrock::recipe::crafting_data(&server.recipe_manager),
            clean_recipes: true,
        };
        if let Ok(data) = client.serialize_packet(&crafting_data) {
            client.send_game_packet(data).await;
        }

        player.on_screen_handler_opened(&player.player_screen_handler);

        {
            let mut abilities = player
                .abilities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            abilities.set_for_gamemode(player.gamemode.load());
        };

        let entity = &player.get_entity();
        let metadata = entity.bedrock_metadata();

        let actor_data = CSetActorData {
            target_runtime_id: VarULong(runtime_id),
            actor_data: metadata,
            synced_properties: PropertySyncData {
                int_entries_list: HashMap::new(),
                float_entries_list: HashMap::new(),
            },
            tick: VarULong(0),
        };
        if let Ok(data) = client.serialize_packet(&actor_data) {
            client.send_game_packet(data).await;
        }
        player.send_abilities_update();

        {
            let command_dispatcher = server.command_dispatcher.load();
            client_suggestions::send_bedrock_commands_packet(&player, server, &command_dispatcher);
        };

        client
            .enqueue_client_packet(&CUpdateAttributes {
                target_runtime_id: VarULong(runtime_id),
                attribute_list: vec![
                    AttributeData {
                        min_value: 0.0,
                        max_value: 3.402_823_5E38,
                        current_value: 0.1,
                        default_min_value: 0.0,
                        default_max_value: 3.402_823_5E38,
                        default_value: 0.1,
                        name: "minecraft:movement".to_string(),
                        modifiers: Vec::new(),
                    },
                    AttributeData {
                        min_value: 0.0,
                        max_value: 3.402_823_5E38,
                        current_value: 0.02,
                        default_min_value: 0.0,
                        default_max_value: 3.402_823_5E38,
                        default_value: 0.02,
                        name: "minecraft:underwater_movement".to_string(),
                        modifiers: Vec::new(),
                    },
                    AttributeData {
                        min_value: 0.0,
                        max_value: 1.0,
                        current_value: 0.08,
                        default_min_value: 0.0,
                        default_max_value: 1.0,
                        default_value: 0.08,
                        name: "minecraft:gravity".to_string(),
                        modifiers: Vec::new(),
                    },
                    AttributeData {
                        min_value: 0.0,
                        max_value: 400.0,
                        current_value: 400.0,
                        default_min_value: 0.0,
                        default_max_value: 400.0,
                        default_value: 400.0,
                        name: "minecraft:air".to_string(),
                        modifiers: Vec::new(),
                    },
                    AttributeData {
                        min_value: 0.0,
                        max_value: 20.0,
                        current_value: player.living_entity.health.load(),
                        default_min_value: 0.0,
                        default_max_value: 20.0,
                        default_value: 20.0,
                        name: "minecraft:health".to_string(),
                        modifiers: Vec::new(),
                    },
                    AttributeData {
                        min_value: 0.0,
                        max_value: 20.0,
                        current_value: player.hunger_manager.level.load().into(),
                        default_min_value: 0.0,
                        default_max_value: 20.0,
                        default_value: 20.0,
                        name: "minecraft:player.hunger".to_string(),
                        modifiers: Vec::new(),
                    },
                ],
                tick: VarULong(0),
            })
            .await;

        // --- MULTIPLAYER BROADCASTING ---

        let gameprofile = &player.gameprofile;

        // 1. Broadcast the new Bedrock player to everyone else (Java + Bedrock)
        let bedrock_player_list = CPlayerList {
            action: CPlayerList::ACTION_ADD,
            entries: vec![PlayerListEntry {
                uuid: gameprofile.id,
                entity_unique_id: VarLong(runtime_id as i64),
                username: gameprofile.name.clone(),
                xuid: String::new(),
                platform_chat_id: String::new(),
                build_platform: BuildPlatform::Unknown,
                skin: (**player.bedrock_skin.load()).clone(),
                is_teacher: false,
                is_host: false,
                is_sub_client: player.client.bedrock().is_some_and(|c| c.is_sub_client()),
                player_color: [0, 0, 0, 0],
            }],
        };

        let gamemode = player.gamemode.load();
        self.broadcast_packet_except_editioned(
            &self.players_not_shown(gameprofile.id),
            &CPlayerInfoUpdate::new(
                (PlayerInfoFlags::ADD_PLAYER
                    | PlayerInfoFlags::UPDATE_GAME_MODE
                    | PlayerInfoFlags::UPDATE_LISTED
                    | PlayerInfoFlags::UPDATE_LATENCY
                    | PlayerInfoFlags::UPDATE_LIST_PRIORITY
                    | PlayerInfoFlags::UPDATE_HAT)
                    .bits(),
                &[pumpkin_protocol::java::client::play::Player {
                    uuid: gameprofile.id,
                    actions: &[
                        PlayerAction::AddPlayer {
                            name: &gameprofile.name,
                            properties: &gameprofile.properties.load(),
                        },
                        PlayerAction::UpdateGameMode(VarInt(gamemode as i32)),
                        PlayerAction::UpdateListed(true),
                        PlayerAction::UpdateLatency(VarInt(0)),
                        PlayerAction::UpdateListOrder(VarInt(0)),
                        PlayerAction::UpdateHat(true),
                    ],
                }],
            ),
            &bedrock_player_list,
        );

        // Vanilla `level.addNewPlayer`: in-range viewers get the spawn from the tracker.
        self.entity_tracker
            .add_entity(&(player.clone() as Arc<dyn EntityBase>), self);

        self.send_player_equipment(&player);
        player
            .living_entity
            .send_current_equipment_attribute_modifiers();

        // Broadcast metadata to Java players so they can correctly interact with the new player
        let skin_parts = player.config.load().skin_parts;

        self.broadcast_skin_parts(
            &[gameprofile.id],
            runtime_id as i32,
            skin_parts,
            &actor_data,
        );

        // 2. Spawn existing players for our new Bedrock client
        let players = self.players.load();

        for existing_player in players
            .iter()
            .filter(|p| p.gameprofile.id != gameprofile.id)
        {
            client
                .send_packet(&existing_player.bedrock_player_list())
                .await;
        }
        // Actors come from the tracker, in range only.
        self.pair_new_player_with_tracked_entities(&player);
        for existing_player in players.iter().filter(|existing| {
            matches!(existing.client.as_ref(), ClientPlatform::SimulatedPlayer(_))
                && !existing.tab_list_listed.load(Ordering::Relaxed)
        }) {
            client
                .send_packet(&existing_player.bedrock_tab_list_update())
                .await;
        }

        player.has_played_before.store(true, Ordering::Relaxed);

        if elsewhere {
            player
                .teleport_world(
                    spawn.world,
                    spawn.spawn_pos,
                    Some(spawn.yaw),
                    Some(spawn.pitch),
                )
                .await;
        }
        self.announce_player_join(&player, server).await;
    }

    /// Lets plugins choose where a joining player appears.
    async fn fire_spawn_location(
        server: &Arc<Server>,
        player: &Arc<Player>,
        (position, yaw, pitch): (Vector3<f64>, f32, f32),
    ) -> PlayerSpawnLocationEvent {
        let event = PlayerSpawnLocationEvent {
            player: player.clone(),
            spawn_pos: position,
            world: player.world(),
            yaw,
            pitch,
            cancelled: false,
        };
        if server
            .plugin_manager
            .has_handlers::<PlayerSpawnLocationEvent>()
        {
            server.plugin_manager.fire(server, event).await
        } else {
            event
        }
    }

    /// Fires the join event after a player has entered this world.
    pub async fn announce_player_join(&self, player: &Arc<Player>, server: &Arc<Server>) {
        let msg_comp = TextComponent::translate_cross(
            translation::java::MULTIPLAYER_PLAYER_JOINED,
            translation::bedrock::MULTIPLAYER_PLAYER_JOINED,
            [TextComponent::text(player.gameprofile.name.clone())],
        )
        .color_named(NamedColor::Yellow);

        let mut event = PlayerJoinEvent::new(player.clone(), msg_comp);
        event = server.plugin_manager.fire(server, event).await;

        if !event.cancelled {
            self.broadcast_system_message(&event.join_message, false);
            info!("{}", event.join_message.to_pretty_console());
        }
        server.notify_update_if_op(player);
    }

    #[expect(clippy::too_many_lines)]
    pub async fn spawn_java_player(
        &self,
        base_config: &BasicConfiguration,
        player: &Arc<Player>,
        server: &Arc<Server>,
    ) {
        let dimensions: Vec<ResourceLocation> = server
            .dimensions
            .iter()
            .map(|d| ResourceLocation::from(d.minecraft_name))
            .collect();

        // This code follows the vanilla packet order
        let entity_id = player.entity_id();
        let gamemode = player.gamemode.load();
        debug!(
            "spawning player {}, entity id {}",
            player.gameprofile.name, entity_id
        );

        let Some(client) = player.client.java() else {
            return;
        };
        let last_death_location = player
            .last_death_location
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        // Send the login packet for our new player
        client
            .send_packet(&CLogin::new(
                entity_id,
                base_config.hardcore,
                &dimensions,
                server
                    .advanced_config
                    .networking
                    .java
                    .max_players
                    .try_into()
                    .unwrap_or(u16::MAX.into()),
                server
                    .advanced_config
                    .networking
                    .java
                    .view_distance
                    .get()
                    .into(), //  TODO: view distance
                server
                    .advanced_config
                    .networking
                    .java
                    .simulation_distance
                    .get()
                    .into(), // TODO: sim view dinstance
                self.level_info.load().game_rules.reduced_debug_info,
                !self.level_info.load().game_rules.immediate_respawn,
                self.level_info.load().game_rules.limited_crafting,
                PlayerSpawnData::new(
                    self.dimension.clone(),
                    biome::hash_seed(self.level.seed.0), // seed
                    gamemode as u8,
                    player
                        .previous_gamemode
                        .load()
                        .map_or(-1, |gamemode| gamemode as i8),
                    false,
                    self.is_flat(),
                    last_death_location,
                    VarInt(player.get_entity().portal_cooldown.load(Ordering::Relaxed) as i32),
                    self.sea_level.into(),
                ),
                server.advanced_config.networking.java.online_mode,
                // This should stay true even when reports are disabled.
                // It prevents the annoying popup when joining the server.
                true,
            ))
            .await;

        // tab list before `level.addNewPlayer`.
        // Java drops a player spawn whose info entry is missing and never retries,
        // so this must precede entity tracking and the first chunks.
        let gameprofile = &player.gameprofile;
        let bedrock_player_list = CPlayerList {
            action: CPlayerList::ACTION_ADD,
            entries: vec![PlayerListEntry {
                uuid: gameprofile.id,
                entity_unique_id: VarLong(entity_id as i64),
                username: gameprofile.name.clone(),
                xuid: String::new(),
                platform_chat_id: String::new(),
                build_platform: BuildPlatform::Unknown,
                skin: (**player.bedrock_skin.load()).clone(),
                is_teacher: false,
                is_host: false,
                is_sub_client: false,
                player_color: [0, 0, 0, 0],
            }],
        };

        let player_actions = [
            PlayerAction::AddPlayer {
                name: &gameprofile.name,
                properties: &gameprofile.properties.load(),
            },
            PlayerAction::UpdateGameMode(VarInt(gamemode as i32)),
            PlayerAction::UpdateListed(true),
            PlayerAction::UpdateLatency(VarInt(0)),
            PlayerAction::UpdateListOrder(VarInt(0)),
            PlayerAction::UpdateHat(true),
        ];
        let java_player = [pumpkin_protocol::java::client::play::Player {
            uuid: gameprofile.id,
            actions: &player_actions,
        }];
        let player_info_update = CPlayerInfoUpdate::new(Self::TAB_LIST_ADD_FLAGS, &java_player);

        // The player itself gets its own entry too.
        let mut not_shown = self.players_not_shown(gameprofile.id);
        not_shown.retain(|id| *id != gameprofile.id);
        self.broadcast_packet_except_editioned(
            &not_shown,
            &player_info_update,
            &bedrock_player_list,
        );

        // If the player has a custom tab_list_name, send an update for it
        if let Some(tab_list_name) = player.get_tab_list_name() {
            let actions = [PlayerAction::UpdateDisplayName(Some(&tab_list_name))];
            let java_player = [pumpkin_protocol::java::client::play::Player {
                uuid: gameprofile.id,
                actions: &actions,
            }];
            self.broadcast_packet_all(&CPlayerInfoUpdate::new(
                PlayerInfoFlags::UPDATE_DISPLAY_NAME.bits(),
                &java_player,
            ));
        }

        // Here, we send all the infos of players who already joined.
        let mut players_tab_list_names = Vec::new();
        {
            let players = self.players.load();
            let mut data_to_process = Vec::new();
            for p in players.iter().filter(|p| {
                p.gameprofile.id != player.gameprofile.id && player.can_see(&p.gameprofile.id)
            }) {
                let props_guard = p.gameprofile.properties.load();
                data_to_process.push((props_guard, p));
            }

            let mut current_player_data = Vec::new();
            for (properties, player) in &data_to_process {
                let chat_session = player
                    .chat_session
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let tab_list_name = player.get_tab_list_name();

                let mut player_actions = vec![PlayerAction::AddPlayer {
                    name: &player.gameprofile.name,
                    properties,
                }];

                if base_config.allow_chat_reports {
                    let initialized = chat_session.session_id != uuid::Uuid::nil()
                        && !chat_session.public_key.is_empty()
                        && !chat_session.signature.is_empty();
                    player_actions.push(PlayerAction::InitializeChat(initialized.then(|| {
                        InitChat {
                            session_id: chat_session.session_id,
                            expires_at: chat_session.expires_at,
                            public_key: chat_session.public_key.clone(),
                            signature: chat_session.signature.clone(),
                        }
                    })));
                }

                player_actions.extend([
                    PlayerAction::UpdateGameMode(VarInt(player.gamemode.load() as i32)),
                    PlayerAction::UpdateListed(player.tab_list_listed.load(Ordering::Relaxed)),
                    PlayerAction::UpdateLatency(VarInt(
                        player.tab_list_latency.load(Ordering::Relaxed),
                    )),
                    PlayerAction::UpdateListOrder(VarInt(
                        player.tab_list_order.load(Ordering::Relaxed),
                    )),
                    PlayerAction::UpdateHat(true),
                ]);
                drop(chat_session);

                current_player_data.push((&player.gameprofile.id, player_actions));

                // Collect tab_list_names for sending later
                if tab_list_name.is_some() {
                    players_tab_list_names.push((player.gameprofile.id, tab_list_name));
                }
            }

            let mut action_flags = PlayerInfoFlags::ADD_PLAYER
                | PlayerInfoFlags::UPDATE_LISTED
                | PlayerInfoFlags::UPDATE_LATENCY
                | PlayerInfoFlags::UPDATE_LIST_PRIORITY
                | PlayerInfoFlags::UPDATE_GAME_MODE
                | PlayerInfoFlags::UPDATE_HAT;
            if base_config.allow_chat_reports {
                action_flags |= PlayerInfoFlags::INITIALIZE_CHAT;
            }

            let entries = current_player_data
                .iter()
                .map(|(id, actions)| java::client::play::Player {
                    uuid: **id,
                    actions,
                })
                .collect::<Vec<_>>();

            debug!("Sending player info to {}", player.gameprofile.name);
            client
                .enqueue_client_packet(&CPlayerInfoUpdate::new(action_flags.bits(), &entries))
                .await;

            // Send tab_list_names for existing players with custom names
            for (player_id, tab_list_name) in &players_tab_list_names {
                if let Some(name) = tab_list_name {
                    let actions = [PlayerAction::UpdateDisplayName(Some(name))];
                    let java_player = [pumpkin_protocol::java::client::play::Player {
                        uuid: *player_id,
                        actions: &actions,
                    }];
                    client
                        .enqueue_client_packet(&CPlayerInfoUpdate::new(
                            PlayerInfoFlags::UPDATE_DISPLAY_NAME.bits(),
                            &java_player,
                        ))
                        .await;
                }
            }
        };

        // Send the current ticking state to the new player so they are in sync.
        server.tick_rate_manager.update_joining_player(player).await;

        // Permissions
        player.send_permission_lvl_update();

        // Difficulty of the world
        player.send_difficulty_update();
        {
            let command_dispatcher = server.command_dispatcher.load();

            client_suggestions::send_c_commands_packet(player, server, &command_dispatcher);
        };
        if client.encoding_version() < JavaMinecraftVersion::V_1_20_2
            && client.encoding_version() >= JavaMinecraftVersion::V_1_13
        {
            let version = client.encoding_version();
            let mut tags = Vec::new();
            for &key in pumpkin_data::tag::RegistryKey::NETWORK_KEYS {
                if pumpkin_data::tag::get_registry_key_tags(version, key)
                    .is_some_and(|map| !map.is_empty())
                {
                    tags.push(key);
                }
            }
            let packet = pumpkin_protocol::java::client::play::CUpdateTagsPlay::new(&tags);
            client.send_packet(&packet).await;
        }

        let (position, yaw, pitch) = if player.has_played_before.load(Ordering::Relaxed) {
            let position = player.position();
            let yaw = player.get_entity().yaw.load(); //info.spawn_angle;
            let pitch = player.get_entity().pitch.load();

            (position, yaw, pitch)
        } else {
            let info = self.level_info.load_full();
            let position = self.find_player_spawn(info.spawn_block()).await;
            (position, info.spawn_yaw, info.spawn_pitch)
        };
        let spawn = Self::fire_spawn_location(server, player, (position, yaw, pitch)).await;
        let elsewhere = spawn.world.uuid != self.uuid;
        let (position, yaw, pitch) = if elsewhere {
            (position, yaw, pitch)
        } else {
            (spawn.spawn_pos, spawn.yaw, spawn.pitch)
        };

        // Load chunks around the real spawn position before teleporting the client there.
        player.living_entity.entity.set_pos(position);
        player.living_entity.entity.set_rotation(yaw, pitch);
        player.living_entity.entity.last_pos.store(position);
        chunker::update_position(player);
        self.send_center_chunk(player).await;

        debug!("Sending player teleport to {}", player.gameprofile.name);
        player.request_teleport(position, yaw, pitch);

        // Vanilla pairs after the teleport; range, watched section and chunk readiness need the spawn position.
        self.pair_new_player_with_tracked_entities(player);

        // Vanilla `level.addNewPlayer`: in-range viewers get the spawn from the tracker.
        self.entity_tracker
            .add_entity(&(player.clone() as Arc<dyn EntityBase>), self);

        // Broadcast metadata to Java players so they can correctly interact with the new player
        let skin_parts = player.config.load().skin_parts;

        self.broadcast_skin_parts(
            &[gameprofile.id],
            entity_id,
            skin_parts,
            &CSetActorData {
                target_runtime_id: VarULong(entity_id as u64),
                actor_data: player.get_entity().bedrock_metadata(),
                synced_properties: PropertySyncData {
                    int_entries_list: HashMap::new(),
                    float_entries_list: HashMap::new(),
                },
                tick: VarULong(0),
            },
        );

        // Spawn players for our client.
        let id = player.gameprofile.id;
        for existing_player in self
            .players
            .load()
            .iter()
            .filter(|c| c.gameprofile.id != id && player.can_see(&c.gameprofile.id))
        {
            Self::with_player_list_entry(existing_player, |java, bedrock| {
                player.client.try_enqueue_packet_editioned(java, bedrock);
            });

            let config = existing_player.config.load();
            let mut buf = Vec::new();
            {
                let meta = Metadata::new(
                    pumpkin_data::tracked_data::player::PLAYER_MODE_CUSTOMISATION,
                    config.skin_parts,
                );
                let _ = meta.write(&mut buf, &CURRENT_MC_VERSION);
            };
            {
                let meta = Metadata::new(
                    pumpkin_data::tracked_data::player::PLAYER_MODE_CUSTOMIZATION_ID,
                    config.skin_parts,
                );
                let _ = meta.write(&mut buf, &CURRENT_MC_VERSION);
            };
            drop(config);
            // END
            buf.put_u8(255);
            client
                .enqueue_client_packet(&CSetEntityMetadata::new(
                    existing_player.get_entity().entity_id.into(),
                    buf.into(),
                ))
                .await;

            {
                let held_item = existing_player.inventory.held_item();
                let equipment_list = {
                    let mut equipment_list =
                        vec![(EquipmentSlot::MAIN_HAND.discriminant(), held_item.clone())];

                    let equipment_guard = existing_player
                        .inventory
                        .entity_equipment
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for (slot, item_stack) in &equipment_guard.equipment {
                        equipment_list.push((slot.discriminant(), item_stack.clone()));
                    }
                    equipment_list
                };

                let equipment: Vec<(i8, ItemStackSerializer)> = equipment_list
                    .iter()
                    .map(|(slot, stack)| (*slot, ItemStackSerializer::from(stack.clone())))
                    .collect();

                let je_packet = CSetEquipment::new(existing_player.entity_id().into(), equipment);

                let be_mob_equipment = pumpkin_protocol::bedrock::client::CMobEquipment {
                    target_runtime_id: (existing_player.entity_id() as u64).into(),
                    item: (&held_item).into(),
                    slot: 0,
                    selected_slot: 0,
                    container_id: 0,
                };

                player
                    .client
                    .enqueue_packet_editioned(&je_packet, &be_mob_equipment)
                    .await;
            }
        }
        player.send_client_information();

        player.send_abilities_update();

        // Sync selected slot
        player.enqueue_set_held_item_packet(&CSetSelectedSlot::new(
            player.get_inventory().get_selected_slot() as i8,
        ));

        if client.encoding_version() >= JavaMinecraftVersion::V_1_20_2 {
            // Start waiting for level chunks. Sets the "Loading Terrain" screen (Added in 1.20.2)
            debug!("Sending waiting chunks to {}", player.gameprofile.name);
            client
                .send_packet(&CGameEvent::new(GameEvent::StartWaitingChunks, 0.0))
                .await;
        }

        let border = self
            .worldborder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .init_packet();
        client.send_packet(&border).await;

        // Sends initial time
        player.send_time(self);

        // Sends initial scoreboard state
        player.send_initial_scoreboard();

        client.send_packet(&self.spawn_position_packet()).await;

        // Send initial weather state
        let (is_raining, rain_level, thunder_level) = self.weather_levels();
        // A plugin may have given the player an own weather already.
        if is_raining && player.get_player_weather().is_none() {
            client
                .enqueue_client_packet(&CGameEvent::new(GameEvent::BeginRaining, 0.0))
                .await;

            client
                .enqueue_client_packet(&CGameEvent::new(GameEvent::RainLevelChange, rain_level))
                .await;
            client
                .enqueue_client_packet(&CGameEvent::new(
                    GameEvent::ThunderLevelChange,
                    thunder_level,
                ))
                .await;
        }

        let player_bossbars = server
            .bossbars
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_player_bars(&player.gameprofile.id)
            .map(|bars| bars.into_iter().cloned().collect::<Vec<_>>());
        if let Some(bossbars) = player_bossbars {
            for bossbar in &bossbars {
                player.send_bossbar(bossbar);
            }
        }

        player.has_played_before.store(true, Ordering::Relaxed);
        player.on_screen_handler_opened(&player.player_screen_handler);

        player.send_active_effects();
        player.breath_manager.send_air_supply(player);
        self.send_player_equipment(player);
        player
            .living_entity
            .send_current_equipment_attribute_modifiers();

        player.send_recipe_book(server);
        if elsewhere {
            player
                .teleport_world(
                    spawn.world,
                    spawn.spawn_pos,
                    Some(spawn.yaw),
                    Some(spawn.pitch),
                )
                .await;
        }
        self.announce_player_join(player, server).await;
    }

    fn send_player_equipment(&self, from: &Player) {
        let held_item = from.inventory.held_item();
        let mut equipment_list = vec![(EquipmentSlot::MAIN_HAND.discriminant(), held_item.clone())];

        let equipment_guard = from
            .inventory
            .entity_equipment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (slot, item_stack) in &equipment_guard.equipment {
            equipment_list.push((slot.discriminant(), item_stack.clone()));
        }
        drop(equipment_guard);

        let equipment: Vec<(i8, ItemStackSerializer)> = equipment_list
            .iter()
            .map(|(slot, stack)| (*slot, ItemStackSerializer::from(stack.clone())))
            .collect();
        let je_packet = CSetEquipment::new(from.entity_id().into(), equipment);

        let be_mob_equipment = pumpkin_protocol::bedrock::client::CMobEquipment {
            target_runtime_id: (from.entity_id() as u64).into(),
            item: (&held_item).into(),
            slot: 0,
            selected_slot: 0,
            container_id: 0,
        };
        let be_offhand_equipment = pumpkin_protocol::bedrock::client::CMobEquipment {
            target_runtime_id: (from.entity_id() as u64).into(),
            item: (&from.inventory.get_slot(
                pumpkin_inventory::player::player_inventory::PlayerInventory::OFF_HAND_SLOT,
            ))
                .into(),
            slot: 0,
            selected_slot: 0,
            container_id: 119,
        };
        let be_armor_equipment = from.living_entity.bedrock_armor_packet(&[]);

        self.send_to_tracking_players_editioned(from.get_entity(), &je_packet, &be_mob_equipment);
        self.send_to_tracking_players_bedrock(from.get_entity(), &be_offhand_equipment);
        self.send_to_tracking_players_bedrock(from.get_entity(), &be_armor_equipment);
    }

    pub fn send_world_info(&self, player: &Arc<Player>) {
        if let ClientPlatform::Java(client) = player.client.as_ref() {
            let border = self
                .worldborder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .init_packet();
            if let Ok(data) = client.serialize_packet(&border) {
                client.try_enqueue_packet(data);
            }
        }

        // TODO: World spawn (compass stuff)

        if let ClientPlatform::Java(client) = player.client.as_ref()
            && client.encoding_version() >= JavaMinecraftVersion::V_1_20_2
        {
            player.try_send_client_packet(&CGameEvent::new(GameEvent::StartWaitingChunks, 0.0));
        }

        player.send_client_information();
        // The client just re-created the player entity (respawn or dimension change), so
        // it dropped its entity data; push it again or things like the second skin layer
        // stay hidden until the next change.
        player.get_entity().refresh_synced_data();

        chunker::update_position(player);
        // Update commands

        player.set_health(20.0);
    }

    pub fn explode(
        self: &Arc<Self>,
        position: Vector3<f64>,
        power: f32,
        interaction: ExplosionInteraction,
    ) {
        let explosion = Explosion::new(power, position, self.get_block_interaction(interaction));
        self.run_explosion(&explosion);
    }

    /// Explodes at `position` with `source` as the entity that exploded.
    pub fn explode_from(
        self: &Arc<Self>,
        source: &dyn EntityBase,
        position: Vector3<f64>,
        power: f32,
        fire: bool,
        interaction: ExplosionInteraction,
    ) {
        let explosion = Explosion::new(power, position, self.get_block_interaction(interaction))
            .with_source(source)
            .with_fire(fire);
        self.run_explosion(&explosion);
    }

    pub fn explode_with_calculator(
        self: &Arc<Self>,
        position: Vector3<f64>,
        power: f32,
        interaction: ExplosionInteraction,
        damage_calculator: Option<Arc<dyn ExplosionDamageCalculator>>,
    ) {
        let mut explosion =
            Explosion::new(power, position, self.get_block_interaction(interaction));
        if let Some(calc) = damage_calculator {
            explosion = explosion.with_damage_calculator(calc);
        }
        self.run_explosion(&explosion);
    }

    #[must_use]
    pub fn get_block_interaction(&self, interaction: ExplosionInteraction) -> BlockInteraction {
        let game_rules = &self.level_info.load().game_rules;
        match interaction {
            ExplosionInteraction::None => BlockInteraction::Keep,
            ExplosionInteraction::Block => {
                Self::get_destroy_type(game_rules.block_explosion_drop_decay)
            }
            ExplosionInteraction::Mob => {
                if game_rules.mob_griefing {
                    Self::get_destroy_type(game_rules.mob_explosion_drop_decay)
                } else {
                    BlockInteraction::Keep
                }
            }
            ExplosionInteraction::Tnt => {
                Self::get_destroy_type(game_rules.tnt_explosion_drop_decay)
            }
            ExplosionInteraction::Trigger => BlockInteraction::TriggerBlock,
            ExplosionInteraction::Standard => BlockInteraction::Destroy,
        }
    }

    #[must_use]
    pub const fn get_destroy_type(drop_decay: bool) -> BlockInteraction {
        if drop_decay {
            BlockInteraction::DestroyWithDecay
        } else {
            BlockInteraction::Destroy
        }
    }

    /// Returns whether it happened, `false` if a plugin cancelled it.
    pub fn run_explosion(self: &Arc<Self>, explosion: &Explosion<'_>) -> bool {
        let position = explosion.center();
        let power = explosion.power();
        // FINAL §3.11 "explosion near a border": the blocks and entities it reaches may belong to
        // another region (`f()` in `global` and when they are this region's).
        let reach = f64::from(power) * 2.0 + 2.0;
        let target = crate::server::regions::access::Target::area(
            Arc::clone(self),
            (position.x, position.z),
            (position.x, position.z),
            reach,
        );
        let Some(block_count) = self.cross_region(&[target], || explosion.explode(self)) else {
            return false;
        };
        let particle = explosion.particle();
        let sound = IdOr::<SoundEvent>::Id(explosion.sound() as u16);
        for player in self.players.load().iter() {
            let knockback = explosion.knockback_of(player.entity_id());
            if knockback.is_none() && player.position().squared_distance_to_vec(&position) > 4096.0
            {
                continue;
            }
            player.try_send_client_packet(&CExplosion::new(
                position,
                power,
                block_count as i32,
                knockback,
                VarInt(particle as i32),
                sound.clone(),
            ));
        }
        true
    }

    pub(crate) fn despawn_dead_java_player_for_bedrock(&self, subject: &Entity) {
        let Some(player) = self.get_player_by_id(subject.entity_id) else {
            return;
        };
        if matches!(player.client.as_ref(), ClientPlatform::Java(_)) {
            self.broadcast_to_chunk_bedrock(
                subject.chunk_pos.load(),
                &CRemoveActor::new(VarLong(subject.entity_id.into())),
            );
        }
    }

    async fn refresh_java_player_for_bedrock(&self, subject: &Player) {
        if !matches!(subject.client.as_ref(), ClientPlatform::Java(_)) {
            return;
        }

        let (player_list, add_player) = subject.bedrock_spawn_packets();
        let remove = CRemoveActor::new(VarLong(subject.entity_id().into()));

        let Some(tracked) = self.entity_tracker.get_tracked_entity(subject.entity_id()) else {
            return;
        };
        for recipient in self.players.load().iter() {
            if tracked.is_seen_by(&recipient.gameprofile.id)
                && let ClientPlatform::Bedrock(client) = recipient.client.as_ref()
            {
                client.send_packet(&remove).await;
                client.send_packet(&player_list).await;
                client.send_packet(&add_player).await;
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    pub async fn respawn_player(self: &Arc<Self>, player: &Arc<Player>, alive: bool) {
        // Before the player moves, so that a dead player's items drop where they died
        player.close_screens_on_removal();

        let last_death_location = player
            .last_death_location
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let data_kept = u8::from(alive);

        let server = self.server.upgrade();
        let default_world = server
            .as_ref()
            .map_or_else(|| self.clone(), |s| s.spawn_world());

        // Copy spawn info from default world level_info to avoid holding lock across await
        let (spawn, spawn_yaw, spawn_pitch) = {
            let info = default_world.level_info.load();
            (info.spawn_block(), info.spawn_yaw, info.spawn_pitch)
        };

        let respawn_point = player
            .respawn_point
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut respawn_block = None;
        let mut missing_respawn_block = false;

        // Get respawn position and dimension
        let (position, yaw, pitch, respawn_dimension) = if let Some(respawn) =
            player.calculate_respawn_point().await
        {
            respawn_block = respawn_point.map(|point| {
                server
                    .as_ref()
                    .map_or_else(
                        || self.clone(),
                        |server| server.get_world_from_dimension(&respawn.dimension),
                    )
                    .get_block(&point.position)
            });
            (
                respawn.position,
                respawn.yaw,
                respawn.pitch,
                respawn.dimension,
            )
        } else {
            // No valid respawn point - send notification if player had one set
            if respawn_point.is_some() {
                missing_respawn_block = true;
                player
                    .send_client_packet(&CGameEvent::new(GameEvent::NoRespawnBlockAvailable, 0.0))
                    .await;
                let mut guard = player
                    .respawn_point
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(point) = guard.as_ref()
                    && !point.force
                {
                    *guard = None;
                }
            }

            (
                default_world.find_player_spawn(spawn).await,
                spawn_yaw,
                spawn_pitch,
                default_world.dimension.clone(),
            )
        };

        // Candidate destination world for a cross-dimension respawn.
        // By name: worlds that plugins made can share the type of another one.
        let candidate_world = if respawn_dimension.minecraft_name == self.dimension.minecraft_name {
            None
        } else {
            server.as_ref().map_or_else(
                || {
                    warn!("Could not get server for cross-dimension respawn");
                    None
                },
                |s| {
                    let worlds = s.worlds.load();
                    worlds
                        .iter()
                        .find(|w| w.dimension.minecraft_name == respawn_dimension.minecraft_name)
                        .cloned()
                },
            )
        };

        // Fire PlayerChangeWorldEvent (cancellable) before the transfer; it runs before
        // the non-cancellable PlayerRespawnEvent, which observes the resolved world.
        let (resolved_world, position, yaw, pitch) = if let Some(new_world) = candidate_world {
            if let Some(ref s) = server {
                let mut event = PlayerChangeWorldEvent {
                    player: player.clone(),
                    previous_world: self.clone(),
                    new_world: new_world.clone(),
                    position,
                    yaw,
                    pitch,
                    cancelled: false,
                };
                event = s.plugin_manager.fire(s, event).await;

                if event.cancelled {
                    (None, position, yaw, pitch)
                } else {
                    (
                        Some(event.new_world),
                        event.position,
                        event.yaw,
                        event.pitch,
                    )
                }
            } else {
                warn!("Server dropped during cross-dimension respawn");
                (None, position, yaw, pitch)
            }
        } else {
            if respawn_dimension.minecraft_name != self.dimension.minecraft_name {
                warn!(
                    "Target world {:?} not found, using world spawn in {:?}",
                    respawn_dimension, self.dimension
                );
            }
            (None, position, yaw, pitch)
        };

        // Cancelled or unresolved cross-dimension respawns fall back to the current
        // world's spawn below; otherwise the resolved values from the event apply.
        let mut respawn_event = PlayerRespawnEvent::new(
            player.clone(),
            self.clone(),
            resolved_world.unwrap_or_else(|| self.clone()),
            position,
            yaw,
            pitch,
            alive,
        );
        respawn_event.bed_spawn = respawn_block.is_some_and(|block| {
            pumpkin_data::tag::Taggable::has_tag(block, &pumpkin_data::tag::Block::MINECRAFT_BEDS)
        });
        respawn_event.anchor_spawn = respawn_block == Some(&Block::RESPAWN_ANCHOR);
        respawn_event.missing_respawn_block = missing_respawn_block;
        if let Some(ref server) = server {
            respawn_event = server.plugin_manager.fire(server, respawn_event).await;
        }
        let PlayerRespawnEvent {
            respawned_world: target_world,
            position,
            yaw,
            pitch,
            ..
        } = respawn_event;

        if target_world.uuid != self.uuid {
            debug!(
                "Cross-dimension respawn: {} -> {}",
                self.dimension.minecraft_name, target_world.dimension.minecraft_name
            );

            let _change = if let Some(server) = &server {
                let Some(change) = player.begin_world_change(server).await else {
                    return;
                };
                Some(change)
            } else {
                None
            };
            // Detach from the old world before publishing into the new one, so no
            // observer sees the player in a world whose chunk manager doesn't match.
            self.remove_player(player, false).await;
            player.unload_watched_chunks(self).await;
            player.change_world_chunks(&self.level, &target_world);
            player.living_entity.entity.set_world(target_world.clone());
            target_world.players.rcu(|current_list| {
                let mut new_list = (**current_list).clone();
                new_list.push(player.clone());
                new_list
            });
        }

        // Send respawn packet with target dimension (using send_packet_now to ensure proper order)
        player
            .send_client_packet(&CRespawn::new(
                PlayerSpawnData::new(
                    target_world.dimension.clone(),
                    biome::hash_seed(target_world.level.seed.0),
                    player.gamemode.load() as u8,
                    player.gamemode.load() as i8,
                    false,
                    target_world.is_flat(),
                    last_death_location,
                    VarInt(player.get_entity().portal_cooldown.load(Ordering::Relaxed) as i32),
                    target_world.sea_level.into(),
                ),
                data_kept,
            ))
            .await;

        // Inform the client of the default spawn position so the client doesn't
        // fall back to (0, 2, 0) while the world reloads (fixes rubberbanding).
        // This must be sent after the CRespawn packet for proper client positioning.
        let spawn_block_pos = BlockPos(Vector3::new(
            position.x.round() as i32,
            position.y.round() as i32,
            position.z.round() as i32,
        ));
        let bedrock_dimension = match target_world.dimension.minecraft_name {
            "minecraft:the_nether" => 1,
            "minecraft:the_end" => 2,
            _ => 0,
        };
        player
            .send_packet_now_editioned(
                &target_world.spawn_position_packet(),
                &pumpkin_protocol::bedrock::client::CSetSpawnPosition {
                    spawn_position_type:
                        pumpkin_protocol::bedrock::client::SpawnPositionType::WorldRespawn,
                    block_position: spawn_block_pos,
                    dimension_type: bedrock_dimension.into(),
                    spawn_block_pos,
                },
            )
            .await;

        // Vanilla `restartClientLoadTimerAfterRespawn`: invulnerable and still until loaded
        player.set_client_loaded(false);
        player.waiting_for_respawn.store(false, Ordering::Relaxed);
        if !alive {
            player.restore_respawn_experience();
        }

        player.get_entity().set_pos(position);
        // Vanilla `PlayerList.respawn` replaces the player with a new `ServerPlayer` that
        // `addRespawnedPlayer` adds last to its entity section, also in the section it died in,
        // last to the level's entities and players, and last to the server's player list.
        player.get_entity().enter_level();
        if target_world.uuid == self.uuid {
            self.players.rcu(|current_list| {
                // A player that disconnected while the respawn awaited is gone for good.
                if !current_list.iter().any(|other| Arc::ptr_eq(other, player)) {
                    return (**current_list).clone();
                }
                let mut new_list: Vec<Arc<Player>> = current_list
                    .iter()
                    .filter(|other| !Arc::ptr_eq(other, player))
                    .cloned()
                    .collect();
                new_list.push(player.clone());
                new_list
            });
        }
        if let Some(ref server) = server {
            server.move_player_to_end(player);
        }
        player.get_entity().set_rotation(yaw, pitch);
        player.get_entity().last_pos.store(position);
        // Restore health last so pickups only resume at the respawn position.
        player.living_entity.reset_state();
        player.respawning.store(false, Ordering::Release);

        // The client forgot them with the respawn packet, and the armor bar shows them
        player
            .living_entity
            .send_current_equipment_attribute_modifiers();

        player.send_permission_lvl_update();

        player.hunger_manager.restart();

        // TODO: difficulty, exp bar, status effect

        // Registered after positioning; a same-dimension respawn keeps its client entities.
        if target_world.uuid == self.uuid {
            // Clients never remove a dead entity themselves, so viewers would keep the corpse.
            target_world
                .entity_tracker
                .respawn_entity(&(player.clone() as Arc<dyn EntityBase>), &target_world);
        } else {
            target_world.add_arriving_player(player);
            target_world
                .entity_tracker
                .repair_respawned_player(player, &target_world);
        }

        // Load chunks and send world info FIRST (before teleport packet)
        target_world.send_world_info(player);
        player.resend_weather_soon();
        target_world.send_center_chunk(player).await;

        // Send teleport packet after at least the center chunk was delivered
        player.request_teleport(position, yaw, pitch);

        target_world.refresh_java_player_for_bedrock(player).await;

        if target_world.uuid != self.uuid
            && let Some(server) = server
        {
            let changed_world_event =
                crate::plugin::api::events::player::player_changed_world::PlayerChangedWorldEvent {
                    player: player.clone(),
                    from_world: self.clone(),
                    to_world: target_world,
                    cancelled: false,
                };
            server
                .plugin_manager
                .fire(&server, changed_world_event)
                .await;
        }
    }

    /// Returns true if enough players are sleeping and we should skip the night.
    pub fn should_skip_night(&self) -> bool {
        let players = self.players.load();

        let eligible_players: Vec<_> = players
            .iter()
            .filter(|player| {
                !player
                    .sleeping_ignored
                    .load(std::sync::atomic::Ordering::Relaxed)
            })
            .collect();
        let player_count = eligible_players.len();
        let sleeping_player_count = eligible_players
            .iter()
            .filter(|player| {
                player.is_sleeping() && player.get_sleep_timer() >= Player::FULL_SLEEP_TICKS
            })
            .count();
        drop(players);

        if player_count == 0 {
            return false;
        }

        let sleep_percentage = self
            .level_info
            .load()
            .game_rules
            .players_sleeping_percentage
            .clamp(0, 100);
        let required_sleeping =
            ((player_count as f64 * sleep_percentage as f64) / 100.0).ceil() as usize;
        let required_sleeping = required_sleeping.max(1);

        sleeping_player_count >= required_sleeping
    }

    // NOTE: This function doesn't actually await on anything, it just spawns two tokio tasks
    /// IMPORTANT: Chunks have to be non-empty
    fn spawn_world_entity_chunks(self: &Arc<Self>, player: Arc<Player>, chunks: Vec<Vector2<i32>>) {
        #[cfg(debug_assertions)]
        let inst = std::time::Instant::now();

        // Note: `chunks` originates from `Cylindrical::changed_chunks`, which is
        // already ordered from closest to farthest from center by the precompiled
        // cylindrical chunk view LUT. No re-sorting needed.

        let mut entity_receiver = self.level.receive_entity_chunks(chunks);
        let level = self.level.clone();
        let world = self.clone();

        player.clone().spawn_task(async move {
            'main: loop {
                let recv_result = tokio::select! {
                    () = player.client.await_close_interrupt() => {
                        debug!("Canceling player packet processing");
                        None
                    },
                    recv_result = entity_receiver.recv() => {
                        recv_result
                    }
                };

                let Some((chunk_weak, _first_load)) = recv_result else {
                    break;
                };

                let Some(chunk) = chunk_weak.upgrade() else {
                    continue;
                };

                let position = Vector2::new(chunk.x, chunk.z);

                if !level.is_chunk_watched(&position) {
                    // No longer watched: don't make its entities live. Leave the
                    // serialized data untouched so the normal unload path persists
                    // it as-is (nothing went live, so there is nothing to save).
                    trace!(
                        "Received entity chunk {:?}, but it is no longer watched; leaving it for the unload path",
                        &position
                    );
                    continue 'main;
                }

                // S8: as the chunk's owner (now, or queued for its next tick start).
                world.activate_entity_chunk_for(&player, chunk);
            }

            #[cfg(debug_assertions)]
            debug!("Chunks queued after {}ms", inst.elapsed().as_millis());
        });
    }

    /// Makes saved entities in a loaded chunk live once.
    pub(crate) fn activate_entity_chunk(
        self: &Arc<Self>,
        chunk: &SyncEntityChunk,
    ) -> Option<Vec<Arc<dyn EntityBase>>> {
        crate::server::regions::region::chunk_system_write(|| self.activate_entity_chunk_now(chunk))
    }

    fn activate_entity_chunk_now(
        self: &Arc<Self>,
        chunk: &SyncEntityChunk,
    ) -> Option<Vec<Arc<dyn EntityBase>>> {
        let entity_nbts = chunk
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if chunk.live.load(Ordering::Acquire)
            || self
                .level
                .is_chunk_unreadable(&Vector2::new(chunk.x, chunk.z))
        {
            return None;
        }

        // The records stay until the next save, so that the chunk is never written without them.
        let mut entities = Vec::new();
        for entity_nbt in entity_nbts.iter() {
            let Some(root) = load_entity_from_nbt(entity_nbt, Vector3::default(), self) else {
                continue;
            };
            for entity in self_and_passengers(&root) {
                match entity.get_mob() {
                    Some(mob) => mob.mob_init_data_tracker(),
                    None => entity.init_data_tracker(),
                }

                // Residual velocity from a saved item drop is stale on the client.
                entity.get_entity().velocity.store(Vector3::default());
                if self.add_entity_silent(entity.clone()) {
                    entities.push(entity);
                }
            }
        }
        chunk.live.store(true, Ordering::Release);
        self.entity_log.record(|| {
            let uuids = entities
                .iter()
                .map(|entity| entity.get_entity().entity_uuid);
            EntityChange::Loaded(Vector2::new(chunk.x, chunk.z), uuids.collect())
        });
        self.loaded_chunks_to_announce
            .push(Vector2::new(chunk.x, chunk.z));
        Some(entities)
    }

    /// Gets a `Player` by an entity id
    pub fn get_player_by_id(&self, id: i32) -> Option<Arc<Player>> {
        self.entity_index
            .player_by_id(&self.players.load_full(), id)
            .inspect(|_| entity_islands::check_reached(id))
    }

    /// Fires the event built by `event`, or returns `None` without building it when no plugin listens.
    pub fn plugin_event<E: Payload + 'static>(&self, event: impl FnOnce() -> E) -> Option<E> {
        let server = self.server.upgrade()?;
        if !server.plugin_manager.has_handlers::<E>() {
            return None;
        }
        Some(server.plugin_manager.fire_blocking(&server, event()))
    }

    /// Whether a plugin listens to `E`, for events whose data is expensive to collect.
    pub fn has_plugin_handlers<E: Payload + 'static>(&self) -> bool {
        self.server
            .upgrade()
            .is_some_and(|server| server.plugin_manager.has_handlers::<E>())
    }

    /// Whether a plugin listens to an event a hopper fires every tick it searches or moves; then
    /// no hopper sleeps, so the plugins hear every one as without the optimisation.
    fn hopper_events_heard(&self) -> bool {
        use crate::plugin::api::events::inventory::{
            hopper_inventory_search::HopperInventorySearchEvent,
            inventory_move_item::InventoryMoveItemEvent,
            inventory_pickup_item::InventoryPickupItemEvent,
        };
        self.has_plugin_handlers::<HopperInventorySearchEvent>()
            || self.has_plugin_handlers::<InventoryMoveItemEvent>()
            || self.has_plugin_handlers::<InventoryPickupItemEvent>()
    }

    /// See `sleep_epoch`.
    pub fn sleep_epoch(&self) -> u32 {
        self.sleep_epoch.load(std::sync::atomic::Ordering::Acquire)
    }

    /// A region of this world merged or split, see `sleep_epoch`.
    pub fn wake_sleepers(&self) {
        self.sleep_epoch
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    /// Whether hoppers may sleep now: no plugin listens to the hopper events. Looked up again
    /// after every change of a handler map, so a hopper checked after a plugin registered a
    /// listener wakes and fires its events like without the optimisation.
    pub fn hoppers_may_sleep(&self) -> bool {
        use std::sync::atomic::Ordering::{Acquire, Release};
        let generation = crate::plugin::handler_generation();
        let cached = self.hopper_listeners.load(Acquire);
        if cached != u64::MAX && cached >> 1 == generation & (u64::MAX >> 1) {
            return cached & 1 == 0;
        }
        // Read after the generation: the maps are at least as new. A store for an older
        // generation never matches a newer one, so racing stores only cost another lookup.
        let heard = self.hopper_events_heard();
        self.hopper_listeners
            .store((generation << 1) | u64::from(heard), Release);
        !heard
    }

    /// Whether a plugin cancelled the event, see [`Self::plugin_event`].
    pub fn cancelled_by_plugin<E: Payload + Cancellable + 'static>(
        &self,
        event: impl FnOnce() -> E,
    ) -> bool {
        self.plugin_event(event)
            .is_some_and(|event| event.cancelled())
    }

    /// Runs `event` while plugins can look up `entity`, which is not in the world yet.
    pub fn with_unplaced_entity<R>(
        &self,
        entity: &Arc<dyn EntityBase>,
        event: impl FnOnce() -> R,
    ) -> R {
        let id = entity.get_entity().entity_id;
        let outermost = self.unplaced_entities.insert(id, entity.clone()).is_none();
        let result = event();
        if outermost {
            self.unplaced_entities.remove(&id);
        }
        result
    }

    /// [`Self::with_unplaced_entity`] for several entities.
    pub fn with_unplaced_entities<R>(
        &self,
        entities: &[Arc<dyn EntityBase>],
        event: impl FnOnce() -> R,
    ) -> R {
        for entity in entities {
            self.unplaced_entities
                .insert(entity.get_entity().entity_id, entity.clone());
        }
        let result = event();
        for entity in entities {
            self.unplaced_entities
                .remove(&entity.get_entity().entity_id);
        }
        result
    }

    /// An entity that a plugin event is about and that is not in the world yet.
    pub fn get_unplaced_entity(
        &self,
        matches: impl Fn(&Entity) -> bool,
    ) -> Option<Arc<dyn EntityBase>> {
        self.unplaced_entities
            .iter()
            .find(|entity| matches(entity.get_entity()))
            .map(|entity| entity.clone())
    }

    /// Gets an entity by an entity id
    pub fn get_entity_by_id(&self, id: i32) -> Option<Arc<dyn EntityBase>> {
        if let Some(entity) = self.entity_index.by_id(&self.entities.load_full(), id) {
            entity_islands::check_reached(id);
            return Some(entity);
        }
        if let Some(player) = self
            .entity_index
            .player_by_id(&self.players.load_full(), id)
        {
            entity_islands::check_reached(id);
            return Some(player as Arc<dyn EntityBase>);
        }
        self.dragon_part(id)
    }

    /// Vanilla `EntityCallbacks.onTrackingStart`, the parts kept here: a dragon's parts go into
    /// `dragonParts`, and the entity's game event listeners register in their section.
    fn on_tracking_start(&self, entity: &Arc<dyn EntityBase>) {
        self.track_dragon_parts(entity);
        if entity
            .get_mob()
            .is_some_and(crate::entity::mob::has_game_event_listener)
        {
            entity.get_entity().register_game_listener();
        }
    }

    /// Vanilla `EntityCallbacks.onTrackingStart` for an ender dragon: its `subEntities` go into
    /// `dragonParts` in order, once the dragon is in the world (not when it is built).
    fn track_dragon_parts(&self, entity: &Arc<dyn EntityBase>) {
        if entity.get_entity().entity_type != &EntityType::ENDER_DRAGON {
            return;
        }
        let Some(dragon) = entity
            .cast_any()
            .downcast_ref::<crate::entity::boss::ender_dragon::EnderDragonEntity>()
        else {
            return;
        };
        let mut map = self
            .dragon_parts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Dragons that left the world since went out at their `onTrackingEnd`.
        map.prune();
        let dragon_id = entity.get_entity().entity_id;
        for part in &dragon.parts {
            let id = part.entity.entity_id;
            map.order.insert(id);
            map.parts.insert(
                id,
                DragonPartEntry {
                    part: Arc::clone(part) as Arc<dyn EntityBase>,
                    dragon: Arc::downgrade(entity),
                    dragon_id,
                },
            );
        }
        self.dragon_parts_view.store(Arc::new(map.in_order()));
    }

    /// The registered dragon parts in map order, without the parts of dragons that left the
    /// world (vanilla removes those at `onTrackingEnd`). Lock-free unless a dragon just left.
    #[expect(
        clippy::rc_buffer,
        reason = "the view is what the `ArcSwap` holds, handed out without a copy"
    )]
    fn live_dragon_parts(&self) -> Arc<Vec<DragonPartEntry>> {
        let view = self.dragon_parts_view.load_full();
        if view.iter().all(DragonPartEntry::dragon_in_world) {
            return view;
        }
        let mut map = self
            .dragon_parts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.prune();
        let view = Arc::new(map.in_order());
        self.dragon_parts_view.store(view.clone());
        view
    }

    /// A part of a dragon that is still in the world.
    fn dragon_part(&self, id: i32) -> Option<Arc<dyn EntityBase>> {
        let parts = self.live_dragon_parts();
        let entry = parts
            .iter()
            .find(|entry| entry.part.get_entity().entity_id == id)?;
        entity_islands::check_reached(entry.dragon_id);
        Some(entry.part.clone())
    }

    /// Vanilla `ServerLevel.dragonParts()`: the parts of the dragons in the world, in the map's
    /// iteration order.
    pub fn dragon_parts(&self) -> Vec<Arc<dyn EntityBase>> {
        self.live_dragon_parts()
            .iter()
            .map(|entry| entry.part.clone())
            .collect()
    }

    /// Vanilla `Level.getEntities(Entity except, AABB, Predicate)`: one section walk with the
    /// players among the other entities, then the dragon parts (`dragonParts()` order) whose box
    /// meets `aabb`, except `except` and the parts of `except`.
    pub fn get_entities_and_parts(
        &self,
        except: Option<&dyn EntityBase>,
        aabb: &BoundingBox,
        predicate: impl Fn(&Arc<dyn EntityBase>) -> bool,
    ) -> Vec<Arc<dyn EntityBase>> {
        let except_id = except.map(|entity| entity.get_entity().entity_id);
        let mut found: Vec<Arc<dyn EntityBase>> = self
            .get_all_at_box(aabb)
            .into_iter()
            .filter(|entity| Some(entity.get_entity().entity_id) != except_id && predicate(entity))
            .collect();
        if self.dragon_parts_view.load().is_empty() {
            return found;
        }
        for entry in self.live_dragon_parts().iter() {
            let part = &entry.part;
            if Some(part.get_entity().entity_id) != except_id
                && Some(entry.dragon_id) != except_id
                && predicate(part)
                && aabb.intersects(&part.get_entity().bounding_box.load())
            {
                // A part is the dragon's: what reaches it reaches the dragon's island.
                entity_islands::check_reached(entry.dragon_id);
                found.push(part.clone());
            }
        }
        found
    }

    /// `EnderDragon.getSubEntities()` of `entity`, empty for every other entity.
    fn sub_parts(entity: &Arc<dyn EntityBase>) -> Vec<Arc<dyn EntityBase>> {
        entity
            .cast_any()
            .downcast_ref::<crate::entity::boss::ender_dragon::EnderDragonEntity>()
            .map(|dragon| {
                dragon
                    .parts
                    .iter()
                    .map(|part| Arc::clone(part) as Arc<dyn EntityBase>)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Gets a `Player` by a username
    pub fn get_player_by_name(&self, name: &str) -> Option<Arc<Player>> {
        for player in self.players.load().iter() {
            if player.gameprofile.name.eq_ignore_ascii_case(name) {
                return Some(player.clone());
            }
        }
        None
    }

    /// All entities at a box, players included, in vanilla's entity section order.
    pub fn get_all_at_box(&self, aabb: &BoundingBox) -> Vec<Arc<dyn EntityBase>> {
        let found = self.get_all_at_box_unchecked(aabb);
        for entity in &found {
            entity_islands::check_reached(entity.get_entity().entity_id);
        }
        found
    }

    /// [`Self::get_all_at_box`] without the island reach check.
    fn get_all_at_box_unchecked(&self, aabb: &BoundingBox) -> Vec<Arc<dyn EntityBase>> {
        self.all_of_type_at_box_unchecked(aabb, |_| true)
    }

    /// Entities of the types `matches` accepts at a box, players among them when it accepts
    /// [`EntityType::PLAYER`], in vanilla's entity section order: one `getEntitiesOfClass`
    /// section walk, not the players after the other entities.
    pub fn get_all_of_type_at_box(
        &self,
        aabb: &BoundingBox,
        matches: impl Fn(&'static EntityType) -> bool,
    ) -> Vec<Arc<dyn EntityBase>> {
        let found = self.all_of_type_at_box_unchecked(aabb, matches);
        for entity in &found {
            entity_islands::check_reached(entity.get_entity().entity_id);
        }
        found
    }

    /// [`Self::get_all_of_type_at_box`] without the island reach check.
    fn all_of_type_at_box_unchecked(
        &self,
        aabb: &BoundingBox,
        matches: impl Fn(&'static EntityType) -> bool,
    ) -> Vec<Arc<dyn EntityBase>> {
        let with_players = matches(&EntityType::PLAYER);
        let mut found: Vec<Arc<dyn EntityBase>> = self
            .entity_index
            .query_types(self.entities.load_full(), *aabb, matches)
            .collect();
        if !with_players {
            return found;
        }
        let entities = found.len();
        found.extend(
            self.entity_index
                .query_players(self.players.load_full(), *aabb)
                .map(|player| player as Arc<dyn EntityBase>),
        );
        if entities > 0 && found.len() > entities {
            // Players share the sections with the other entities. One sort of the two sorted
            // runs, each key read once (a player moving in a parallel phase changes its key).
            entity_index::sort_in_section_order(&mut found, |entity| {
                entity.get_entity().section_order()
            });
        }
        found
    }

    /// [`Self::get_all_at_box`] without the entities of kinds that can never be pushed, in the
    /// same order (`unpushable_skip`); for the pushing and cramming check.
    pub fn get_pushable_kinds_at_box(&self, aabb: &BoundingBox) -> Vec<Arc<dyn EntityBase>> {
        self.get_pushable_kinds_for(aabb, None)
    }

    pub(crate) fn get_pushable_kinds_for(
        &self,
        aabb: &BoundingBox,
        pusher: Option<i32>,
    ) -> Vec<Arc<dyn EntityBase>> {
        self.entity_index
            .query_pushable(self.entities.load_full(), *aabb, pusher)
            .chain(
                self.entity_index
                    .query_players(self.players.load_full(), *aabb)
                    .map(|p| p as Arc<dyn EntityBase>),
            )
            .inspect(|entity| entity_islands::check_reached(entity.get_entity().entity_id))
            .collect()
    }

    // Gets all non Player entities at a Box
    pub fn get_entities_at_box(&self, aabb: &BoundingBox) -> Vec<Arc<dyn EntityBase>> {
        self.entity_index
            .query(self.entities.load_full(), *aabb)
            .inspect(|entity| entity_islands::check_reached(entity.get_entity().entity_id))
            .collect()
    }

    /// Non-player entities at a box whose type passes `matches`, in list order.
    pub fn get_entities_of_type_at_box(
        &self,
        aabb: &BoundingBox,
        matches: impl Fn(&'static EntityType) -> bool,
    ) -> Vec<Arc<dyn EntityBase>> {
        self.entity_index
            .query_types(self.entities.load_full(), *aabb, matches)
            .inspect(|entity| entity_islands::check_reached(entity.get_entity().entity_id))
            .collect()
    }

    /// How many entities of type `kind` (not players) are at a box.
    pub(crate) fn count_of_kind(&self, aabb: &BoundingBox, kind: &'static EntityType) -> usize {
        self.entity_index
            .query_types(self.entities.load_full(), *aabb, |other| other == kind)
            .count()
    }

    // Gets all Player entities at a Box
    pub fn get_players_at_box(&self, aabb: &BoundingBox) -> Vec<Arc<Player>> {
        self.entity_index
            .query_players(self.players.load_full(), *aabb)
            .inspect(|player| entity_islands::check_reached(player.entity_id()))
            .collect()
    }

    /// Retrieves a player by their unique UUID.
    ///
    /// This function searches the world's active player list for a player with the specified UUID.
    /// If found, it returns an `Arc<Player>` reference to the player. Otherwise, it returns `None`.
    ///
    /// # Arguments
    ///
    /// * `id`: The UUID of the player to retrieve.
    ///
    /// # Returns
    ///
    /// An `Option<Arc<Player>>` containing the player if found, or `None` if not.
    pub fn get_player_by_uuid(&self, id: uuid::Uuid) -> Option<Arc<Player>> {
        self.entity_index
            .player_by_uuid(&self.players.load_full(), id)
            .inspect(|player| entity_islands::check_reached(player.entity_id()))
    }

    /// Retrieves an entity by their unique UUID.
    ///
    /// This function searches the world's entities for one with the specified UUID.
    /// If found, it returns an `Arc<dyn EntityBase>` reference to that entity. Otherwise, it returns `None`.
    ///
    /// # Arguments
    ///
    /// * `id`: The UUID of the entity to retrieve.
    ///
    /// # Returns
    ///
    /// An `Option<Arc<dyn EntityBase>>` containing the player if found, or `None` if not.
    pub fn get_entity_by_uuid(&self, id: uuid::Uuid) -> Option<Arc<dyn EntityBase>> {
        self.entity_index
            .by_uuid(&self.entities.load_full(), id)
            .inspect(|entity| entity_islands::check_reached(entity.get_entity().entity_id))
    }

    /// Gets a list of players whose location equals the given position in the world.
    ///
    /// It iterates through the players in the world and checks their location. If the player's location matches the
    /// given position, it will add this to a `Vec` which it later returns. If no
    /// player was found in that position, it will just return an empty `Vec`.
    ///
    /// # Arguments
    ///
    /// * `position`: The position the function will check.
    pub fn get_players_by_pos(&self, position: BlockPos) -> Vec<Arc<Player>> {
        self.players
            .load()
            .iter()
            .filter_map(|player| {
                let player_block_pos = player.get_entity().block_pos.load().0;
                (position.0.x == player_block_pos.x
                    && position.0.y == player_block_pos.y
                    && position.0.z == player_block_pos.z)
                    .then(|| Arc::clone(player))
            })
            .collect::<_>()
    }

    /// Gets the nearby players around a given world position.
    /// It "creates" a sphere and checks if whether players are inside
    /// and returns a `HashMap` where the UUID is the key and the `Player`
    /// object is the value.
    ///
    /// # Arguments
    /// * `pos`: The center of the sphere.
    /// * `radius`: The radius of the sphere. The higher the radius, the more area will be checked (in every direction).
    pub fn get_nearby_players(&self, pos: Vector3<f64>, radius: f64) -> Vec<Arc<Player>> {
        let radius_squared = radius.powi(2);

        self.players
            .load()
            .iter()
            .filter_map(|player| {
                let player_pos = player.get_entity().pos.load();
                (player_pos.squared_distance_to_vec(&pos) <= radius_squared).then(|| {
                    entity_islands::check_reached(player.entity_id());
                    player.clone()
                })
            })
            .collect()
    }

    pub fn get_nearby_entities(
        &self,
        pos: Vector3<f64>,
        radius: f64,
    ) -> HashMap<uuid::Uuid, Arc<dyn EntityBase>> {
        let radius_squared = radius.powi(2);

        self.entities
            .load()
            .iter()
            .filter_map(|entity| {
                let entity_pos = entity.get_entity().pos.load();
                (entity_pos.squared_distance_to_vec(&pos) <= radius_squared).then(|| {
                    entity_islands::check_reached(entity.get_entity().entity_id);
                    (entity.get_entity().entity_uuid, entity.clone())
                })
            })
            .collect()
    }

    /// Closest player that satisfies `predicate`. Unlike [`Self::get_closest_player`], a nearer
    /// player failing the predicate does not hide a farther one that passes it.
    pub fn get_nearest_player(
        &self,
        pos: Vector3<f64>,
        radius: f64,
        predicate: impl Fn(&Arc<Player>) -> bool,
    ) -> Option<Arc<Player>> {
        self.get_nearby_players(pos, radius)
            .into_iter()
            .filter(|player| predicate(player))
            .min_by(|a, b| {
                a.get_entity()
                    .pos
                    .load()
                    .squared_distance_to_vec(&pos)
                    .total_cmp(&b.get_entity().pos.load().squared_distance_to_vec(&pos))
            })
    }

    /// Closest entity that satisfies `predicate`. See [`Self::get_nearest_player`] for why this is
    /// not [`Self::get_closest_entity`] followed by a check.
    pub fn get_nearest_entity(
        &self,
        pos: Vector3<f64>,
        radius: f64,
        entity_types: Option<&[&'static EntityType]>,
        predicate: impl Fn(&Arc<dyn EntityBase>) -> bool,
    ) -> Option<Arc<dyn EntityBase>> {
        let radius_squared = radius.powi(2);
        // Equally near entities: the first in vanilla's section order wins (`getNearestEntity`
        // keeps the first of a list from `getEntitiesOfClass`), not a hash map's random order.
        self.entities
            .load()
            .iter()
            .filter_map(|entity| {
                let distance = entity.get_entity().pos.load().squared_distance_to_vec(&pos);
                (distance <= radius_squared).then(|| {
                    entity_islands::check_reached(entity.get_entity().entity_id);
                    (distance, entity)
                })
            })
            .filter(|(_, entity)| {
                entity_types.is_none_or(|types| types.contains(&entity.get_entity().entity_type))
                    && predicate(entity)
            })
            .min_by(|(a_distance, a), (b_distance, b)| {
                a_distance.total_cmp(b_distance).then_with(|| {
                    a.get_entity()
                        .section_order()
                        .cmp(&b.get_entity().section_order())
                })
            })
            .map(|(_, entity)| entity.clone())
    }

    /// The players whose position lies in `aabb`, in player list order (vanilla
    /// `ServerEntityGetter.getNearbyPlayers(conditions, source, bb)` before its conditions).
    pub fn players_with_position_in(&self, aabb: &BoundingBox) -> Vec<Arc<Player>> {
        self.players
            .load()
            .iter()
            .filter(|player| aabb.contains(player.get_entity().pos.load()))
            .inspect(|player| entity_islands::check_reached(player.entity_id()))
            .cloned()
            .collect()
    }

    /// Vanilla `EntityGetter.getNearestPlayer(x, y, z, range, predicate)`: the players in list
    /// order, strictly closer than `range` (a negative range is unlimited), the first of equally
    /// near players.
    pub fn nearest_player_within(
        &self,
        pos: Vector3<f64>,
        range: f64,
        predicate: impl Fn(&Arc<Player>) -> bool,
    ) -> Option<Arc<Player>> {
        let mut best: Option<(f64, Arc<Player>)> = None;
        for player in self.players.load().iter() {
            if !predicate(player) {
                continue;
            }
            let dist = player.get_entity().pos.load().squared_distance_to_vec(&pos);
            if (range < 0.0 || dist < range * range)
                && best.as_ref().is_none_or(|(best, _)| dist < *best)
            {
                best = Some((dist, player.clone()));
            }
        }
        best.map(|(_, player)| {
            entity_islands::check_reached(player.entity_id());
            player
        })
    }

    pub fn get_closest_player(&self, pos: Vector3<f64>, radius: f64) -> Option<Arc<Player>> {
        self.get_nearest_player(pos, radius, |_| true)
    }

    /// Gets the closest entity to a position, with optional filtering by entity type.
    ///
    /// # Arguments
    ///
    /// * `pos` - The position to search around.
    /// * `radius` - The radius to search within.
    /// * `entity_types` - Optional array of entity types to filter by. If None, all entity types are included.
    ///
    /// # Returns
    ///
    /// The closest entity that matches the filter criteria, or None if no entities are found.
    pub fn get_closest_entity(
        &self,
        pos: Vector3<f64>,
        radius: f64,
        entity_types: Option<&[&'static EntityType]>,
    ) -> Option<Arc<dyn EntityBase>> {
        self.get_nearest_entity(pos, radius, entity_types, |_| true)
    }

    /// Adds entities to the provided [`Vec`] that satisfy a particular condition and are
    /// present in the provided [`BoundingBox`].
    ///
    /// # Arguments
    ///
    /// * `list`: The `Vec` to add to.
    /// * `max_list_capacity`: The maximum capacity of `list` for adding entities. If this limit is reached, no more
    ///   entities will be added to the list. If `list` already reaches this limit, nothing happens.
    /// * `bounding_box`: The bounding box to filter any added entities.
    /// * `predicate`: A predicate function, which has to be `true` for an entity to be added to the list.
    pub fn extend_entities_in_box_where(
        &self,
        list: &mut Vec<Arc<dyn EntityBase>>,
        max_list_capacity: usize,
        bounding_box: BoundingBox,
        predicate: impl Fn(&dyn EntityBase) -> bool,
    ) {
        if list.len() >= max_list_capacity {
            return;
        }
        // One walk over the entity sections, players among the other entities (vanilla
        // `getEntities(EntityTypeTest, AABB, Predicate, List, int)`).
        for entity in self.get_all_at_box_unchecked(&bounding_box) {
            // After a dragon, its parts that pass (vanilla tests them without the box).
            let parts = Self::sub_parts(&entity);
            if predicate(entity.as_ref()) {
                entity_islands::check_reached(entity.get_entity().entity_id);
                list.push(entity);
                // Vanilla `getEntities(..., maxResults)` stops once the list holds `maxResults`.
                if list.len() >= max_list_capacity {
                    return;
                }
            }
            for part in parts {
                if predicate(part.as_ref()) {
                    list.push(part);
                    if list.len() >= max_list_capacity {
                        return;
                    }
                }
            }
        }
    }

    /// Adds entities to the provided [`Vec`] that satisfy a particular condition.
    ///
    /// # Arguments
    ///
    /// * `list`: The `Vec` to add to.
    /// * `max_list_capacity`: The maximum capacity of `list` for adding entities. If this limit is reached, no more
    ///   entities will be added to the list. If `list` already reaches this limit, nothing happens.
    /// * `predicate`: A predicate function, which has to be `true` for an entity to be added to the list.
    pub fn extend_entities_where(
        &self,
        list: &mut Vec<Arc<dyn EntityBase>>,
        max_list_capacity: usize,
        predicate: impl Fn(&dyn EntityBase) -> bool,
    ) {
        if list.len() >= max_list_capacity {
            return;
        }
        // Vanilla `ServerLevel.getEntities(EntityTypeTest, Predicate, List, int)` walks the
        // level's `EntityLookup` in the order the entities were added, the players among the
        // other entities (no dragon parts here). Only what passes is cloned.
        let entities = self.entities.load();
        let players = self.players.load();
        for (_, slot) in level_order(&entities, &players) {
            let entity: &dyn EntityBase = match slot {
                LevelSlot::Entity(index) => entities[index].as_ref(),
                LevelSlot::Player(index) => players[index].as_ref(),
            };
            if !predicate(entity) {
                continue;
            }
            entity_islands::check_reached(entity.get_entity().entity_id);
            list.push(match slot {
                LevelSlot::Entity(index) => entities[index].clone(),
                LevelSlot::Player(index) => players[index].clone() as Arc<dyn EntityBase>,
            });
            // Vanilla `getEntities(..., maxResults)` stops once the list holds `maxResults`.
            if list.len() >= max_list_capacity {
                return;
            }
        }
    }

    /// Every entity of the world, players included, in the order they were added to the level
    /// (vanilla `EntityLookup`), by [`Entity::level_entry`]: the lists themselves need not be in
    /// that order (entities spawned in parallel player turns go in as the turns finish).
    pub fn entities_in_level_order(&self) -> Vec<Arc<dyn EntityBase>> {
        let entities = self.entities.load();
        let players = self.players.load();
        level_order(&entities, &players)
            .into_iter()
            .map(|(_, slot)| match slot {
                LevelSlot::Entity(index) => entities[index].clone(),
                LevelSlot::Player(index) => players[index].clone() as Arc<dyn EntityBase>,
            })
            .collect()
    }

    /// Adds a player to the world and broadcasts a join message if enabled.
    ///
    /// This function takes a player's UUID and an `Arc<Player>` reference.
    /// It inserts the player into the world's `current_players` map using the UUID as the key.
    /// Additionally, it broadcasts a join message to all connected players in the world.
    ///
    /// # Arguments
    ///
    /// * `player`: An `Arc<Player>` reference to the player object.
    pub fn add_player(&self, player: &Arc<Player>) -> Result<(), String> {
        player.get_entity().enter_level();
        self.players.rcu(|current_list| {
            let mut new_list = (**current_list).clone();
            new_list.push(player.clone());
            new_list
        });
        // Entity tracking starts in the spawn path, after the tab list reached viewers.
        if matches!(player.client.as_ref(), ClientPlatform::SimulatedPlayer(_)) {
            Self::with_player_list_entry(player, |java, bedrock| {
                self.broadcast_packet_except_editioned(
                    &self.players_not_shown(player.gameprofile.id),
                    java,
                    bedrock,
                );
            });
            self.entity_tracker
                .add_entity(&(player.clone() as Arc<dyn EntityBase>), self);
            self.broadcast_simulated_player_tab_list_visibility(player);
        }
        Ok(())
    }

    /// Tab-list add entry for `player` from its stored state, as Java and Bedrock packets.
    fn with_player_list_entry<R>(
        player: &Player,
        f: impl FnOnce(&CPlayerInfoUpdate<'_>, &CPlayerList) -> R,
    ) -> R {
        let profile = &player.gameprofile;
        let properties = profile.properties.load();
        let actions = [
            PlayerAction::AddPlayer {
                name: &profile.name,
                properties: &properties,
            },
            PlayerAction::UpdateGameMode(VarInt(player.gamemode.load() as i32)),
            PlayerAction::UpdateListed(player.tab_list_listed.load(Ordering::Relaxed)),
            PlayerAction::UpdateLatency(VarInt(player.tab_list_latency.load(Ordering::Relaxed))),
            PlayerAction::UpdateListOrder(VarInt(player.tab_list_order.load(Ordering::Relaxed))),
            PlayerAction::UpdateHat(true),
        ];
        let entry = [pumpkin_protocol::java::client::play::Player {
            uuid: profile.id,
            actions: &actions,
        }];
        f(
            &CPlayerInfoUpdate::new(Self::TAB_LIST_ADD_FLAGS, &entry),
            &player.bedrock_player_list(),
        )
    }

    /// The player itself and the players of this world that plugins hid it from.
    fn players_not_shown(&self, id: uuid::Uuid) -> Vec<uuid::Uuid> {
        let mut ids = vec![id];
        if crate::entity::visibility::in_use() {
            ids.extend(
                self.players
                    .load()
                    .iter()
                    .filter(|viewer| viewer.gameprofile.id != id && !viewer.can_see(&id))
                    .map(|viewer| viewer.gameprofile.id),
            );
        }
        ids
    }

    /// Adds the tab list entry of `player` on the client of `viewer`, or removes it.
    pub(crate) fn send_player_list_entry_to(player: &Player, viewer: &Player, visible: bool) {
        if !visible {
            Self::with_player_list_removal(player, |java, bedrock| {
                viewer.try_enqueue_packet_editioned(java, bedrock);
            });
            return;
        }
        Self::with_player_list_entry(player, |java, bedrock| {
            viewer.try_enqueue_packet_editioned(java, bedrock);
        });
        if let Some(name) = player.get_tab_list_name() {
            let actions = [PlayerAction::UpdateDisplayName(Some(&name))];
            viewer.try_send_client_packet(&CPlayerInfoUpdate::new(
                PlayerInfoFlags::UPDATE_DISPLAY_NAME.bits(),
                &[pumpkin_protocol::java::client::play::Player {
                    uuid: player.gameprofile.id,
                    actions: &actions,
                }],
            ));
        }
    }

    /// Removal of the tab list entry of `player`, as Java and Bedrock packets.
    fn with_player_list_removal<R>(
        player: &Player,
        f: impl FnOnce(&CRemovePlayerInfo<'_>, &CPlayerList) -> R,
    ) -> R {
        let uuid = player.gameprofile.id;
        f(
            &CRemovePlayerInfo::new(&[uuid]),
            &CPlayerList {
                action: CPlayerList::ACTION_REMOVE,
                entries: vec![PlayerListEntry {
                    uuid,
                    entity_unique_id: VarLong(i64::from(player.entity_id())),
                    username: player.gameprofile.name.clone(),
                    xuid: String::new(),
                    platform_chat_id: String::new(),
                    build_platform: BuildPlatform::Unknown,
                    skin: Skin::steve(),
                    is_teacher: false,
                    is_host: false,
                    is_sub_client: player.client.bedrock().is_some_and(|c| c.is_sub_client()),
                    player_color: [0, 0, 0, 0],
                }],
            },
        )
    }

    /// The tracker entry of an entity or player of this world.
    pub fn tracked_entity_by_uuid(
        &self,
        id: uuid::Uuid,
    ) -> Option<Arc<entity_tracker::TrackedEntity>> {
        let entity_id = self
            .entity_index
            .player_by_uuid(&self.players.load_full(), id)
            .map(|player| player.entity_id())
            .or_else(|| {
                self.entity_index
                    .by_uuid(&self.entities.load_full(), id)
                    .map(|entity| entity.get_entity().entity_id)
            })?;
        self.entity_tracker.get_tracked_entity(entity_id)
    }

    /// Publishes a player from another world -> tab list first, Java drops spawns without it.
    pub fn add_arriving_player(&self, player: &Arc<Player>) {
        let id = player.gameprofile.id;
        Self::with_player_list_entry(player, |java, bedrock| {
            self.broadcast_packet_except_editioned(&self.players_not_shown(id), java, bedrock);
        });
        for existing in self
            .players
            .load()
            .iter()
            .filter(|p| p.gameprofile.id != id && player.can_see(&p.gameprofile.id))
        {
            Self::with_player_list_entry(existing, |java, bedrock| {
                player.client.try_enqueue_packet_editioned(java, bedrock);
            });
        }

        self.entity_tracker
            .add_entity(&(player.clone() as Arc<dyn EntityBase>), self);
        if matches!(player.client.as_ref(), ClientPlatform::SimulatedPlayer(_)) {
            self.broadcast_simulated_player_tab_list_visibility(player);
        }
    }

    pub(crate) fn broadcast_simulated_player_tab_list_visibility(&self, player: &Player) {
        let packet = player.bedrock_tab_list_update();
        let players = self.players.load();
        Self::broadcast_bedrock_grouped(
            &packet,
            players
                .iter()
                .filter_map(|recipient| match recipient.client.as_ref() {
                    ClientPlatform::Bedrock(client) => Some(client),
                    ClientPlatform::Java(_) | ClientPlatform::SimulatedPlayer(_) => None,
                }),
        );
    }

    /// Sends the centre chunk ahead of the teleport and records it as held.
    pub async fn send_center_chunk(&self, player: &Player) {
        let ClientPlatform::Java(java_client) = player.client.as_ref() else {
            return;
        };
        let center_chunk = player.get_entity().chunk_pos.load();
        let epoch = player.chunk_send_epoch.load(Ordering::Relaxed);
        let chunk = self
            .level
            .get_or_fetch_chunk(center_chunk, std::clone::Clone::clone)
            .await;
        // A cancelled `ChunkSend` keeps the chunk pending -> the batch path fires it again,
        // and parks it for a later retry if cancelled there too.
        if java_client
            .send_chunks(&[chunk])
            .await
            .sent
            .contains(&center_chunk)
        {
            let mut sender = player
                .chunk_sender
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // A world change resets the sender under this lock, after bumping the epoch,
            // so the chunk of the old world is not recorded in the new world's sender
            if player.chunk_send_epoch.load(Ordering::Relaxed) == epoch {
                sender.mark_sent_out_of_band(center_chunk);
            }
        }
    }

    /// Must only be called after the player's own `CLogin` packet has been sent.
    pub fn pair_new_player_with_tracked_entities(&self, player: &Arc<Player>) {
        self.entity_tracker
            .pair_new_player_with_tracked_entities(player, self);
    }

    /// Removes a player from the world and broadcasts a disconnect message if enabled.
    ///
    /// This function removes a player from the world based on their `Player` reference.
    /// It performs the following actions:
    ///
    /// 1. Removes the player from the `current_players` map using their UUID.
    /// 2. Broadcasts a `CRemovePlayerInfo` packet to all connected players to inform them about the player leaving.
    /// 3. Removes the player's entity from the world using its entity ID.
    /// 4. Optionally sends a disconnect message to all other players notifying them about the player leaving.
    ///
    /// # Arguments
    ///
    /// * `player`: A reference to the `Player` object to be removed.
    /// * `fire_event`: A boolean flag indicating whether to fire a `PlayerLeaveEvent` event.
    ///
    /// # Notes
    ///
    /// - This function assumes `broadcast_packet_expect` and `remove_entity` are defined elsewhere.
    /// - The disconnect message sending is currently optional. Consider making it a configurable option.
    pub async fn remove_player(
        &self,
        player: &Arc<Player>,
        fire_event: bool,
    ) -> Option<Arc<Player>> {
        let mut removed_player: Option<Arc<Player>> = None;

        self.players.rcu(|current_list| {
            let mut new_list = (**current_list).clone();
            // Find the player before we filter them out
            let pos = new_list
                .iter()
                .position(|p| p.gameprofile.id == player.gameprofile.id);
            if let Some(pos) = pos {
                removed_player = Some(new_list.remove(pos));
            }
            new_list
        });
        if let Some(ref player) = removed_player {
            self.waypoints.remove_player(self, player);
            self.entity_tracker
                .remove_entity(player.as_ref() as &dyn EntityBase, self);
            let entity_id = player.entity_id();

            Self::with_player_list_removal(player, |java, bedrock| {
                self.broadcast_editioned(java, bedrock);
            });

            self.broadcast_editioned(
                &CRemoveEntities::new(&[entity_id.into()]),
                &CRemoveActor::new(VarLong(entity_id as i64)),
            );

            if fire_event {
                let msg_comp = TextComponent::translate_cross(
                    translation::java::MULTIPLAYER_PLAYER_LEFT,
                    translation::bedrock::MULTIPLAYER_PLAYER_LEFT,
                    [TextComponent::text(player.gameprofile.name.clone())],
                )
                .color_named(NamedColor::Yellow);
                let mut event = PlayerLeaveEvent::new(player.clone(), msg_comp);

                if let Some(server) = self.server.upgrade() {
                    self.unplaced_entities.insert(entity_id, player.clone());
                    event = server.plugin_manager.fire(&server, event).await;
                    self.unplaced_entities.remove(&entity_id);

                    if !event.cancelled {
                        for player in self.players.load().iter() {
                            player.send_system_message(&event.leave_message);
                        }
                        info!("{}", event.leave_message.to_pretty_console());
                    }
                }
            }
        }
        removed_player
    }

    #[expect(clippy::needless_pass_by_value)]
    pub fn spawn_entity_non_save(&self, entity: Arc<dyn EntityBase>) {
        self.assert_owned(entity.get_entity().chunk_pos.load(), "add_entity");
        self.entity_tracker.add_entity(&entity, self);
        self.with_spawn_state_at(entity.get_entity().chunk_pos.load(), |state| {
            state.add_entity(self, entity.as_ref());
        });

        entity.get_entity().enter_level();
        self.entities.rcu(|current_entities| {
            let mut new_entities = (**current_entities).clone();
            new_entities.push(entity.clone());
            new_entities
        });
        self.on_tracking_start(&entity);
        entity.get_entity().bounding_box.stamp_for_sleepers();
        self.entity_log
            .record(|| EntityChange::Added(entity.get_entity().entity_uuid));
        self.record_tick_spawn(entity.get_entity().entity_id);
        self.add_pending_riders(&entity);
    }

    /// Records the sequential order of an entity spawned while an entity ticks.
    fn record_tick_spawn(&self, entity_id: i32) {
        if let Some(order) = order::next_entity_order() {
            if let Some(region) = self.current_region() {
                region
                    .hot
                    .tick_spawns
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((order, entity_id));
                return;
            }
            self.tick_spawns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((order, entity_id));
        }
    }

    /// Moves entities spawned by islands into sequential order, which is their next tick order.
    fn order_tick_spawns(&self, scope: &TickScope<'_>) {
        let mut spawns = std::mem::take(
            &mut *scope
                .tick_spawns(self)
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if spawns.len() < 2 {
            return;
        }
        spawns.sort_unstable();
        let rank: FxHashMap<i32, usize> = spawns
            .iter()
            .enumerate()
            .map(|(rank, (_, entity_id))| (*entity_id, rank))
            .collect();
        self.entities.rcu(|current_entities| {
            let (mut spawned, mut kept): (Vec<_>, Vec<_>) = current_entities
                .iter()
                .cloned()
                .partition(|entity| rank.contains_key(&entity.get_entity().entity_id));
            spawned.sort_by_key(|entity| rank[&entity.get_entity().entity_id]);
            kept.append(&mut spawned);
            kept
        });
    }

    /// Adds the riders a mob queued while being finalized (vanilla `addFreshEntityWithPassengers`).
    fn add_pending_riders(&self, vehicle: &Arc<dyn EntityBase>) {
        let Some(mob) = vehicle.get_mob() else {
            return;
        };
        if let Some(own_vehicle) = mob.get_mob_entity().take_pending_vehicle() {
            // Taken first so this mob mounts before the vehicle's other riders.
            let riders = own_vehicle
                .get_mob()
                .map(|vehicle| vehicle.get_mob_entity().take_pending_riders())
                .unwrap_or_default();
            // A jockey can mount a mob that is already in the world.
            if self
                .get_entity_by_id(own_vehicle.get_entity().entity_id)
                .is_none()
            {
                own_vehicle.init_data_tracker();
                self.add_entity_silent(own_vehicle.clone());
            }
            own_vehicle
                .get_entity()
                .add_passenger(own_vehicle.clone(), vehicle.clone());
            for rider in riders {
                rider.init_data_tracker();
                self.add_entity_silent(rider.clone());
                own_vehicle
                    .get_entity()
                    .add_passenger(own_vehicle.clone(), rider);
            }
        }
        for rider in mob.get_mob_entity().take_pending_riders() {
            rider.init_data_tracker();
            self.add_entity_silent(rider.clone());
            vehicle.get_entity().add_passenger(vehicle.clone(), rider);
        }
    }

    /// Returns `false` when a plugin cancels the [`EntitySpawnEvent`], the [`ItemSpawnEvent`] of an
    /// item or the [`ProjectileLaunchEvent`] of a projectile.
    ///
    /// [`ItemSpawnEvent`]: crate::plugin::api::events::entity::item_spawn::ItemSpawnEvent
    /// [`EntitySpawnEvent`]: crate::plugin::api::events::entity::entity_spawn::EntitySpawnEvent
    /// [`ProjectileLaunchEvent`]: crate::plugin::api::events::entity::projectile_launch::ProjectileLaunchEvent
    pub fn spawn_entity(self: &Arc<Self>, entity: Arc<dyn EntityBase>) -> bool {
        self.spawn_entity_for(entity, CreatureSpawnReason::Default)
    }

    /// [`Self::spawn_entity`] with the reason plugins are told. The riders of the entity get it too.
    pub fn spawn_entity_for(
        self: &Arc<Self>,
        entity: Arc<dyn EntityBase>,
        reason: CreatureSpawnReason,
    ) -> bool {
        if entity.get_item_entity().is_some() && drop_capture::capture(&entity) {
            return true;
        }
        if !self.spawn_allowed(&entity, reason) {
            return false;
        }
        if let Some(mob) = entity.get_mob() {
            let (vehicle, riders) = mob.get_mob_entity().pending_mounts();
            // A jockey can mount a mob that is already in the world.
            let vehicle =
                vehicle.filter(|it| self.get_entity_by_id(it.get_entity().entity_id).is_none());
            if vehicle.is_some_and(|it| !self.spawn_allowed(&it, CreatureSpawnReason::Mount))
                || riders.iter().any(|it| !self.spawn_allowed(it, reason))
            {
                return false;
            }
        }

        entity.init_data_tracker();
        self.add_entity_silent(entity)
    }

    /// Fires the events of an entity that is about to be added, `false` if a plugin refused it.
    fn spawn_allowed(
        self: &Arc<Self>,
        entity: &Arc<dyn EntityBase>,
        reason: CreatureSpawnReason,
    ) -> bool {
        let base = entity.get_entity();
        let cancelled = self.with_unplaced_entity(entity, || {
            entity.get_projectile_owner().is_some_and(|owner| {
                self.cancelled_by_plugin(|| {
                    crate::plugin::api::events::entity::projectile_launch::ProjectileLaunchEvent::new(
                        base.entity_id,
                        owner.get(self).map(|owner| owner.get_entity().entity_id),
                    )
                })
            }) || entity.get_item_entity().is_some_and(|item| {
                self.cancelled_by_plugin(|| {
                    let name = item
                        .get_item_stack()
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .item
                        .registry_key
                        .to_string();
                    crate::plugin::api::events::entity::item_spawn::ItemSpawnEvent::new(
                        base.entity_id,
                        base.pos.load(),
                        name,
                    )
                })
            }) || self.cancelled_by_plugin(|| {
                crate::plugin::api::events::entity::entity_spawn::EntitySpawnEvent {
                    entity_id: base.entity_id,
                    entity_type: base.entity_type.id.to_string(),
                    position: base.pos.load(),
                    world: self.clone(),
                    spawn_reason: reason.as_str(),
                    cancelled: false,
                }
            })
        });
        // A plugin may also have removed it.
        !cancelled && !base.is_removed()
    }

    /// Fires `PreCreatureSpawnEvent`. `None` if the mob may be made, else whether the plugin gives
    /// up the whole group.
    pub fn pre_spawn_refused(
        self: &Arc<Self>,
        entity_type: &'static EntityType,
        position: Vector3<f64>,
        reason: CreatureSpawnReason,
        spawner_pos: Option<BlockPos>,
        player: Option<&Arc<Player>>,
    ) -> Option<bool> {
        self.plugin_event(|| {
            crate::plugin::api::events::entity::pre_creature_spawn::PreCreatureSpawnEvent {
                world: self.clone(),
                position,
                entity_type: entity_type.resource_name.to_string(),
                spawn_reason: reason.as_str(),
                spawner_pos,
                player: player.cloned(),
                abort: false,
                cancelled: false,
            }
        })
        .filter(|event| event.cancelled)
        .map(|event| event.abort)
    }

    /// Fires [`CreatureSpawnEvent`], then spawns the entity; `false` if either event is cancelled.
    ///
    /// [`CreatureSpawnEvent`]: crate::plugin::api::events::entity::creature_spawn::CreatureSpawnEvent
    pub fn spawn_creature(
        self: &Arc<Self>,
        entity: Arc<dyn EntityBase>,
        reason: CreatureSpawnReason,
        player: Option<Arc<Player>>,
    ) -> bool {
        let base = entity.get_entity();
        if self.with_unplaced_entity(&entity, || {
            self.cancelled_by_plugin(|| {
                crate::plugin::api::events::entity::creature_spawn::CreatureSpawnEvent::new(
                    base.entity_id,
                    base.entity_type.resource_name.to_string(),
                    base.pos.load(),
                    self.clone(),
                    reason,
                    player,
                )
            })
        }) {
            return false;
        }
        self.spawn_entity_for(entity, reason)
    }

    #[expect(clippy::needless_pass_by_value)]
    pub fn add_entity_silent(&self, entity: Arc<dyn EntityBase>) -> bool {
        let base_entity = entity.get_entity();
        self.assert_owned(base_entity.chunk_pos.load(), "add_entity");
        if base_entity.removed.load(Ordering::Acquire) {
            return false;
        }

        // Atomically reserve the UUID against concurrent spawns, existing entities, and online
        // players before touching `spawn_state` or `entity_tracker`. Keeping insertion into
        // `self.entities` last guarantees `remove_entity` cannot outrun tracker registration.
        let Some(pending_guard) =
            self.entity_index
                .try_claim_entity_uuid(base_entity.entity_uuid, || {
                    self.entities
                        .load()
                        .iter()
                        .any(|e| e.get_entity().entity_uuid == base_entity.entity_uuid)
                        || self
                            .players
                            .load()
                            .iter()
                            .any(|p| p.get_entity().entity_uuid == base_entity.entity_uuid)
                })
        else {
            return false;
        };

        // The entity stays live-only: it is written to its chunk's saved data on
        // unload (see `save_entities_by_chunk`), never at spawn, so it can't be both live and
        // serialized at once (which would double it on the next reload).
        self.with_spawn_state_at(entity.get_entity().chunk_pos.load(), |state| {
            state.add_entity(self, entity.as_ref());
        });
        self.entity_tracker.add_entity(&entity, self);
        base_entity.enter_level();
        self.entities.rcu(|current_entities| {
            let mut new_entities = (**current_entities).clone();
            new_entities.push(entity.clone());
            new_entities
        });
        self.on_tracking_start(&entity);
        entity.get_entity().bounding_box.stamp_for_sleepers();
        drop(pending_guard);
        self.entity_log
            .record(|| EntityChange::Added(base_entity.entity_uuid));
        self.record_tick_spawn(base_entity.entity_id);
        self.add_pending_riders(&entity);
        true
    }

    pub fn remove_entity(&self, entity: &dyn EntityBase) {
        self.discard_entity(entity);
    }

    /// Returns whether this call claimed the entity's removal.
    pub(crate) fn discard_entity(&self, entity: &dyn EntityBase) -> bool {
        self.discard_entity_for(entity, RemovalReason::Discarded)
    }

    /// [`Self::discard_entity`] with vanilla's removal reason (e.g. `CHANGED_DIMENSION`, which
    /// a warden's anger keeps by UUID).
    pub(crate) fn discard_entity_for(
        &self,
        entity: &dyn EntityBase,
        reason: RemovalReason,
    ) -> bool {
        self.assert_owned(entity.get_entity().chunk_pos.load(), "discard_entity");
        // Entity::remove passes its base projection; retain the registered living owner.
        let registered = self.get_entity_by_id(entity.get_entity().entity_id);
        let entity = registered.as_deref().unwrap_or(entity);
        let base_entity = entity.get_entity();
        if base_entity
            .removal_reason
            .compare_exchange(None, Some(reason))
            .is_err()
        {
            return false;
        }
        base_entity.removed.store(true, Ordering::Release);

        if let Some(vehicle) = base_entity.get_vehicle() {
            vehicle
                .get_entity()
                .remove_passenger_on_disconnect(base_entity.entity_id);
        }
        let passengers = base_entity
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for passenger in passengers {
            base_entity.remove_passenger(passenger.get_entity().entity_id);
        }

        if registered.is_some() {
            self.with_spawn_state_at(entity.get_entity().chunk_pos.load(), |state| {
                state.remove_entity(self, entity);
            });
        }
        self.entity_tracker.remove_entity(entity, self);
        self.entities.rcu(|current_entities| {
            let mut new_entities = (**current_entities).clone();
            new_entities.retain(|e| e.get_entity().entity_id != base_entity.entity_id);
            new_entities
        });
        if registered.is_some() {
            self.entity_log
                .record(|| EntityChange::Removed(base_entity.entity_uuid));
        }
        if let Some(mob) = entity.get_mob() {
            let finish = || mob.get_mob_entity().finish_removal(mob);
            match &registered {
                // What it leaves behind can concern plugins, they still need to find it then.
                Some(registered) if base_entity.is_cube() => {
                    self.with_unplaced_entity(registered, finish);
                }
                _ => finish(),
            }
        }
        true
    }

    fn lock_announced_chunks(&self) -> std::sync::MutexGuard<'_, FxHashSet<Vector2<i32>>> {
        self.announced_chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn entity_ids_in_chunk(&self, pos: Vector2<i32>) -> Vec<i32> {
        self.entities
            .load()
            .iter()
            .filter(|entity| saved_chunk_pos(entity.as_ref()) == pos)
            .map(|entity| entity.get_entity().entity_id)
            .collect()
    }

    /// Fires `ChunkLoad` and `EntitiesLoadEvent` for chunks that are complete now.
    fn announce_loaded_chunks(self: &Arc<Self>) {
        while let Some(pos) = self.loaded_chunks_to_announce.pop() {
            let complete = self.level.is_chunk_loaded(&pos)
                && self
                    .level
                    .read_entity_chunk_sync(&pos, |chunk| chunk.live.load(Ordering::Acquire))
                    .unwrap_or(false);
            if !complete || !self.lock_announced_chunks().insert(pos) {
                continue;
            }
            // Paper LevelChunk.loadCallback: ChunkLoadEvent(needsDecoration), then
            // EntitiesLoadEvent, then ChunkPopulateEvent for a new chunk. The flag is
            // taken only here, after the guard, so a skipped pass does not consume it.
            // Unreadable stand-ins are never saved and would be "new" on every load;
            // Paper replaces such a chunk once and saves it, so it is new only once.
            let is_new_chunk =
                self.level.take_new_chunk(&pos) && !self.level.is_chunk_unreadable(&pos);
            self.plugin_event(|| ChunkLoad {
                world: self.clone(),
                chunk_pos: pos,
                is_new_chunk,
                cancelled: false,
            });
            self.plugin_event(|| EntitiesLoadEvent {
                world: self.clone(),
                chunk_x: pos.x,
                chunk_z: pos.y,
                entity_ids: self.entity_ids_in_chunk(pos),
            });
            if is_new_chunk {
                self.populate_chunk(pos);
            }
        }
    }

    /// Fires `EntitiesUnloadEvent` and `ChunkUnloadEvent` while everything is still there.
    async fn announce_unloading_chunks(&self, chunks: &FxHashSet<Vector2<i32>>) {
        let (Some(server), Some(world)) = (self.server.upgrade(), self.weak_self()) else {
            return;
        };
        let Some(world) = world.upgrade() else {
            return;
        };
        let plugins = &server.plugin_manager;
        for pos in chunks {
            if !self.lock_announced_chunks().remove(pos) {
                continue;
            }
            if plugins.has_handlers::<EntitiesUnloadEvent>() {
                let event = EntitiesUnloadEvent {
                    world: world.clone(),
                    chunk_x: pos.x,
                    chunk_z: pos.y,
                    entity_ids: self.entity_ids_in_chunk(*pos),
                };
                plugins.fire(&server, event).await;
            }
            if plugins.has_handlers::<ChunkUnloadEvent>() {
                let event = ChunkUnloadEvent {
                    world: world.clone(),
                    chunk_x: pos.x,
                    chunk_z: pos.y,
                };
                plugins.fire(&server, event).await;
            }
        }
    }

    pub async fn remove_entities_in_chunks(
        &self,
        chunks: impl IntoIterator<Item = impl std::borrow::Borrow<Vector2<i32>>>,
    ) {
        let chunks_set: FxHashSet<_> = chunks
            .into_iter()
            .map(|c| *c.borrow())
            .filter(|pos| !self.level.is_chunk_retained(pos))
            .collect();
        if !chunks_set.is_empty() {
            self.announce_unloading_chunks(&chunks_set).await;
            self.unload_entities_in_chunks(&chunks_set).await;
        }
    }

    async fn unload_entities_in_chunks(&self, chunks_set: &FxHashSet<Vector2<i32>>) {
        if let Some((world, server)) = self.unload_needs_owner(chunks_set) {
            self.unload_entities_in_owners(&world, &server, chunks_set)
                .await;
            return;
        }
        // K3: generated entities still waiting for these chunks' owner are unloaded with them.
        self.add_unloading_generated(chunks_set);
        let mut entities_to_remove = Vec::new();

        self.entities.rcu(|current_entities| {
            entities_to_remove.clear();
            let mut new_entities = (**current_entities).clone();
            new_entities.retain(|entity| {
                let pos = saved_chunk_pos(entity.as_ref());
                if chunks_set.contains(&pos) {
                    entities_to_remove.push(entity.clone());
                    false
                } else {
                    true
                }
            });
            new_entities
        });

        self.save_entities_by_chunk(&entities_to_remove, chunks_set.iter().copied(), true)
            .await;
        crate::entity::fire_unload_remove_events(self, &entities_to_remove);
        let mut unloaded: FxHashMap<_, Vec<_>> = FxHashMap::default();
        for entity in &entities_to_remove {
            unloaded
                .entry(saved_chunk_pos(entity.as_ref()))
                .or_default()
                .push(entity.get_entity().entity_uuid);
        }
        for (chunk_pos, uuids) in unloaded {
            self.entity_log
                .record(|| EntityChange::Unloaded(chunk_pos, uuids));
        }

        // A chunk-system write (S6 interim, see `chunk_system_write`); no await inside.
        crate::server::regions::region::chunk_system_write(|| {
            for entity in entities_to_remove {
                let base = entity.get_entity();
                if base
                    .removal_reason
                    .compare_exchange(None, Some(RemovalReason::UnloadedToChunk))
                    .is_ok()
                {
                    base.removed.store(true, Ordering::Release);
                }
                self.entity_tracker.remove_entity(entity.as_ref(), self);
                self.with_spawn_state_at(entity.get_entity().chunk_pos.load(), |state| {
                    state.remove_entity(self, entity.as_ref());
                });
                if let Some(mob) = entity.get_mob() {
                    mob.get_mob_entity().finish_removal(mob);
                }
            }
        });
    }

    /// Region mode (S12): the server when a player's join (`Server::admit_player`) or quit
    /// (`Player::remove`) runs as a core root that borrows the player's region first. `None` in
    /// `global` and without core roots.
    pub(crate) fn region_quit_server(&self) -> Option<Arc<crate::server::Server>> {
        self.regions.get()?;
        if !crate::server::regions::access::regions_active() {
            return None;
        }
        let server = self.server.upgrade()?;
        server.plugin_manager.core_roots()?;
        Some(server)
    }

    /// Region mode (S12, FINAL §5 S12 "unload by the owner region"): the world and server when
    /// a chunk of `chunks` has an owner region and the unload must run inside it. `None` in
    /// `global`, without core roots (S7's config region mode keeps the chunk-system write), when
    /// no chunk has an owner, or when this already is code of every owner.
    fn unload_needs_owner(
        &self,
        chunks: &FxHashSet<Vector2<i32>>,
    ) -> Option<(Arc<Self>, Arc<crate::server::Server>)> {
        let regions = self.regions.get()?;
        if !crate::server::regions::access::regions_active() {
            return None;
        }
        let here = crate::server::regions::region::with_current_in(self.instance_id, |region| {
            region.map(|region| region.id)
        });
        if !chunks.iter().any(|chunk| {
            regions
                .owner_id(*chunk)
                .is_some_and(|owner| Some(owner) != here)
        }) {
            return None;
        }
        let server = self.server.upgrade()?;
        server.plugin_manager.core_roots()?;
        let world = self.weak_self()?.upgrade()?;
        Some((world, server))
    }

    /// [`Self::unload_entities_in_chunks`] inside the owner regions: one core root borrows the
    /// owners of `chunks`, so none of their entities is in the middle of a turn while it is
    /// taken out of the world and serialized (FINAL §3.11 "chunk unload of entities"). The
    /// records go into the chunks after the root, as they would after the chunk-system write.
    /// Chunks of a region excluded from the save (a driver that hung at shutdown) are left as
    /// they are.
    async fn unload_entities_in_owners(
        &self,
        world: &Arc<Self>,
        server: &Arc<crate::server::Server>,
        chunks: &FxHashSet<Vector2<i32>>,
    ) {
        use crate::server::regions::access::{self, Access, Target};
        let regions = self.regions.get();
        let excluded = |chunk: &Vector2<i32>| {
            regions
                .and_then(|regions| regions.owner_id(*chunk))
                .is_some_and(crate::server::save_cut::is_excluded)
        };
        let chunks: FxHashSet<Vector2<i32>> = chunks
            .iter()
            .copied()
            .filter(|chunk| !excluded(chunk))
            .collect();
        if chunks.is_empty() {
            return;
        }
        let (groups, removed) = server
            .plugin_manager
            .run_as_core_root_async(async {
                for chunk in &chunks {
                    let _ = access::ensure(Target::Chunk(world.clone(), *chunk), Access::Write);
                }
                // K3: generated entities still waiting for these owners are unloaded with them.
                self.add_unloading_generated(&chunks);
                let mut removed = Vec::new();
                self.entities.rcu(|current_entities| {
                    removed.clear();
                    let mut new_entities = (**current_entities).clone();
                    new_entities.retain(|entity| {
                        if chunks.contains(&saved_chunk_pos(entity.as_ref())) {
                            removed.push(entity.clone());
                            false
                        } else {
                            true
                        }
                    });
                    new_entities
                });
                let groups = entity_records_by_chunk(&removed, &|_| false);
                for entity in &removed {
                    let base = entity.get_entity();
                    if base
                        .removal_reason
                        .compare_exchange(None, Some(RemovalReason::UnloadedToChunk))
                        .is_ok()
                    {
                        base.removed.store(true, Ordering::Release);
                    }
                    self.entity_tracker.remove_entity(entity.as_ref(), self);
                    self.with_spawn_state_at(base.chunk_pos.load(), |state| {
                        state.remove_entity(self, entity.as_ref());
                    });
                    if let Some(mob) = entity.get_mob() {
                        mob.get_mob_entity().finish_removal(mob);
                    }
                }
                (groups, removed)
            })
            .await;
        self.merge_entity_records_by_chunk(
            groups,
            chunks.iter().copied(),
            true,
            &FxHashSet::default(),
        )
        .await;
        let mut unloaded: FxHashMap<_, Vec<_>> = FxHashMap::default();
        for entity in &removed {
            unloaded
                .entry(saved_chunk_pos(entity.as_ref()))
                .or_default()
                .push(entity.get_entity().entity_uuid);
        }
        for (chunk_pos, uuids) in unloaded {
            self.entity_log
                .record(|| EntityChange::Unloaded(chunk_pos, uuids));
        }
    }

    pub(crate) fn set_block_breaking(
        &self,
        from: &Entity,
        location: BlockPos,
        progress: BlockBreakingProgress,
    ) {
        let chunk_pos = location.chunk_position(); // pumpkin's BlockPos already has this method
        let (stage, bedrock_event) = match progress {
            BlockBreakingProgress::Start { stage, speed } => (
                stage,
                Some((
                    LevelEvent::BlockStartBreak,
                    bedrock_block_breaking_rate(speed),
                )),
            ),
            BlockBreakingProgress::Update { stage, speed } => (
                stage,
                speed.map(|speed| {
                    (
                        LevelEvent::BlockUpdateBreak,
                        bedrock_block_breaking_rate(speed),
                    )
                }),
            ),
            BlockBreakingProgress::Stop => (-1, Some((LevelEvent::BlockStopBreak, 0))),
        };
        let je_packet = CSetBlockDestroyStage::new(from.entity_id.into(), location, stage as i8);

        if let Some((event_id, data)) = bedrock_event {
            let be_packet = CLevelEvent {
                event_id: VarInt(event_id as i32),
                position: Vector3::new(
                    location.0.x as f32,
                    location.0.y as f32,
                    location.0.z as f32,
                ),
                data: VarInt(data),
            };

            if let Some(player) = self.get_player_by_uuid(from.entity_uuid)
                && let ClientPlatform::Bedrock(client) = player.client.as_ref()
                && let Ok(packet_data) = client.serialize_packet(&be_packet)
            {
                client.try_enqueue_packet(packet_data);
            }

            self.broadcast_to_chunk_except_editioned(
                chunk_pos,
                &[from.entity_uuid],
                &je_packet,
                &be_packet,
            );
        } else {
            self.broadcast_to_chunk_except(chunk_pos, &[from.entity_uuid], &je_packet);
        }
    }

    pub fn set_block_state(
        self: &Arc<Self>,
        position: &BlockPos,
        block_state_id: BlockStateId,
        flags: BlockFlags,
    ) -> BlockStateId {
        if !self.is_in_build_limit(*position) {
            return Block::AIR.default_state.id;
        }
        self.assert_owned(position.chunk_position(), "set_block_state");
        if growth::is_capturing(self) {
            let replaced_block_state_id = self.get_block_state_id(position);
            growth::capture_block(self, position, block_state_id, flags);
            return replaced_block_state_id;
        }
        let replaced_block_state_id = self
            .write_block_state_if(position, block_state_id, |_| true)
            .unwrap_or(Block::AIR.default_state.id);
        self.on_block_state_set(position, replaced_block_state_id, block_state_id, flags)
    }

    /// `set_block_state`, but only when `condition` accepts the current state. The check and
    /// the write are atomic, so a block another task placed in between is never overwritten.
    /// Returns the replaced state, or `None` when nothing was written.
    pub fn set_block_state_if(
        self: &Arc<Self>,
        position: &BlockPos,
        block_state_id: BlockStateId,
        flags: BlockFlags,
        condition: impl Fn(BlockStateId) -> bool,
    ) -> Option<BlockStateId> {
        if !self.is_in_build_limit(*position) {
            return None;
        }
        if growth::is_capturing(self) {
            let replaced_block_state_id = self.get_block_state_id(position);
            return condition(replaced_block_state_id).then(|| {
                growth::capture_block(self, position, block_state_id, flags);
                replaced_block_state_id
            });
        }
        let replaced_block_state_id =
            self.write_block_state_if(position, block_state_id, condition)?;
        Some(self.on_block_state_set(position, replaced_block_state_id, block_state_id, flags))
    }

    /// Writes the state into the loaded chunk
    fn write_block_state_if(
        &self,
        position: &BlockPos,
        block_state_id: BlockStateId,
        condition: impl Fn(BlockStateId) -> bool,
    ) -> Option<BlockStateId> {
        let (chunk_coordinate, relative) = position.chunk_and_chunk_relative_position();
        self.level
            .read_chunk_sync(&chunk_coordinate, |chunk| {
                let replaced_block_state_id = chunk.set_block_absolute_y_if(
                    relative.x as usize,
                    relative.y,
                    relative.z as usize,
                    block_state_id,
                    &condition,
                )?;
                if replaced_block_state_id != block_state_id {
                    // Sleeping hoppers that look at this block look again.
                    let at = position.0;
                    pumpkin_util::lith::stamps::bump_block(at.x, at.y, at.z);
                    // Mark chunk dirty if it isn't already
                    if !chunk.is_dirty() {
                        chunk.mark_dirty(true);
                    }
                }
                Some(replaced_block_state_id)
            })
            .flatten()
    }

    /// Everything `set_block_state` does after the chunk write: callbacks, neighbour updates,
    /// client sync, POI and lighting.
    fn update_poi(
        &self,
        position: &BlockPos,
        old_state_id: BlockStateId,
        new_state_id: BlockStateId,
    ) {
        let old = PoiType::from_state_id(old_state_id.as_u16());
        let new = PoiType::from_state_id(new_state_id.as_u16());
        if old == new {
            return;
        }
        let mut poi = self
            .portal_poi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if old.is_some() {
            poi.remove(position);
        }
        if let Some(poi_type) = new {
            poi.add_poi(*position, poi_type);
        }
    }

    #[expect(clippy::too_many_lines)]
    fn on_block_state_set(
        self: &Arc<Self>,
        position: &BlockPos,
        replaced_block_state_id: BlockStateId,
        block_state_id: BlockStateId,
        flags: BlockFlags,
    ) -> BlockStateId {
        // Vanilla `Level.setBlock`'s `updateLimit`: from the shape update that makes this write,
        // else the default of a plain `setBlock`. Taken first, so writes the callbacks below
        // make get the default, as in vanilla.
        let update_limit = neighbor_updater::take_write_update_limit();
        if !flags.contains(BlockFlags::FORCE_STATE) && replaced_block_state_id == block_state_id {
            return block_state_id;
        }

        let old_block = Block::from_state_id(replaced_block_state_id);
        let new_block = Block::from_state_id(block_state_id);
        let is_new_block = old_block != new_block;
        let block_moved = flags.contains(BlockFlags::MOVED);

        let old_type = old_block.default_state.block_entity_type;
        // Beds only have one for Bedrock clients, the block data does not know it.
        let loses_block_entity = if old_type == u16::MAX {
            old_block == &Block::STRAW_BED
                || pumpkin_data::tag::Taggable::has_tag(
                    old_block,
                    &pumpkin_data::tag::Block::MINECRAFT_BEDS,
                )
        } else {
            old_type != new_block.default_state.block_entity_type
        };
        if is_new_block
            && loses_block_entity
            && let Some(entity) = self.get_block_entity(position)
        {
            if !flags.contains(BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK) {
                // A shulker box keeps its loot table in the dropped item.
                if !entity.as_any().is::<ShulkerBoxBlockEntity>() {
                    crate::block::blocks::chests::unpack_loot_table(self, &entity, None);
                }
                entity.on_block_replaced(self, position);
            }
            self.remove_block_entity(position);
        }

        if (is_new_block
            || pumpkin_data::tag::Taggable::has_tag(
                new_block,
                &pumpkin_data::tag::Block::MINECRAFT_RAILS,
            ))
            && (flags.contains(BlockFlags::NOTIFY_NEIGHBORS) || block_moved)
        {
            self.block_registry.on_state_replaced(
                self,
                old_block,
                position,
                replaced_block_state_id,
                block_moved,
                flags,
            );
        }

        if !flags.contains(BlockFlags::SKIP_BLOCK_ADDED_CALLBACK)
            && self.get_block(position) == new_block
            && (is_new_block
                || self
                    .block_registry
                    .get_pumpkin_block(new_block.id)
                    .is_some_and(|block| block.placed_on_state_change()))
        {
            self.on_block_placed(
                position,
                new_block,
                block_state_id,
                replaced_block_state_id,
                block_moved,
            );
        } else if flags.contains(BlockFlags::SKIP_BLOCK_ADDED_CALLBACK)
            && is_new_block
            && new_block.default_state.block_entity_type != u16::MAX
            && self.get_block_entity(position).is_none()
            && let Some(entity) =
                crate::block::entities::create_block_entity_for_state(block_state_id, *position)
        {
            self.add_block_entity(entity);
        }
        // Vanilla `LiquidBlock.onPlace` also runs when only the water level changes.
        if !is_new_block
            && new_block == &Block::WATER
            && !flags.contains(BlockFlags::SKIP_BLOCK_ADDED_CALLBACK)
            && self.get_block_state_id(position) == block_state_id
        {
            crate::block::blocks::bubble_column::on_water_state_changed(
                self,
                position,
                block_state_id,
            );
        }

        // Level.java setBlock
        if self.get_block_state_id(position) == block_state_id {
            if flags.contains(BlockFlags::NOTIFY_LISTENERS) {
                self.send_block_updated(position, replaced_block_state_id, block_state_id);
            }

            if flags.contains(BlockFlags::NOTIFY_NEIGHBORS) {
                self.update_neighbors_at(position, old_block, None);
                if block_state_id.has_analog_output_signal() {
                    self.update_neighbour_for_output_signal(position, new_block);
                }
            }

            // Vanilla: `(updateFlags & UPDATE_KNOWN_SHAPE) == 0 && updateLimit > 0`, the shape
            // updates at `updateLimit - 1`.
            if !flags.contains(BlockFlags::UPDATE_KNOWN_SHAPE) && update_limit > 0 {
                let mut neighbour_update_flags = flags;
                neighbour_update_flags.remove(BlockFlags::NOTIFY_NEIGHBORS);
                neighbour_update_flags.remove(BlockFlags::SKIP_DROPS);
                neighbor_updater::with_shape_update_limit(update_limit - 1, || {
                    self.block_registry.prepare(
                        self,
                        position,
                        old_block,
                        replaced_block_state_id,
                        neighbour_update_flags,
                    );
                    // Vanilla `blockState.updateNeighbourShapes`: the written state, for all six.
                    self.block_registry.update_neighbors(
                        self,
                        position,
                        block_state_id,
                        neighbour_update_flags,
                    );
                    self.block_registry.prepare(
                        self,
                        position,
                        new_block,
                        block_state_id,
                        neighbour_update_flags,
                    );
                });
            }

            self.update_poi(position, replaced_block_state_id, block_state_id);
        }

        let old_state = replaced_block_state_id.to_state();
        let new_state = block_state_id.to_state();
        if pumpkin_world::lighting::LightEngine::has_different_light_properties(
            old_state, new_state,
        ) {
            self.level
                .light_engine
                .update_lighting_at(&self.level, *position);
        }

        replaced_block_state_id
    }

    /// Runs the placed callbacks for a block and its fluid, like vanilla `BlockState.onPlace`.
    pub(crate) fn on_block_placed(
        self: &Arc<Self>,
        position: &BlockPos,
        new_block: &Block,
        block_state_id: BlockStateId,
        replaced_block_state_id: BlockStateId,
        moved: bool,
    ) {
        self.block_registry.on_placed(
            self,
            new_block,
            block_state_id,
            position,
            replaced_block_state_id,
            moved,
        );
        let new_fluid = self.get_fluid(position);
        self.block_registry.on_placed_fluid(
            self,
            new_fluid,
            block_state_id,
            position,
            replaced_block_state_id,
            moved,
        );
    }

    pub fn break_block(
        self: &Arc<Self>,
        position: &BlockPos,
        cause: Option<&Arc<Player>>,
        flags: BlockFlags,
    ) -> Option<BlockStateId> {
        let broken = self.break_block_inner(position, cause, flags, None)?;
        let state_id = broken.state_id;
        if let Some(player) = cause {
            self.finish_player_break(position, player, broken);
        }
        Some(state_id)
    }

    /// [`Self::break_block`] for a player who still uses the tool.
    /// [`Self::finish_player_break`] has to follow.
    pub(crate) fn start_player_break(
        self: &Arc<Self>,
        position: &BlockPos,
        player: &Arc<Player>,
        flags: BlockFlags,
    ) -> Option<BrokenBlock> {
        self.break_block_inner(position, Some(player), flags, None)
    }

    /// Fires [`BlockDropItemEvent`], then lets the items and the experience appear.
    ///
    /// [`BlockDropItemEvent`]: crate::plugin::block::block_drop_item::BlockDropItemEvent
    pub(crate) fn finish_player_break(
        self: &Arc<Self>,
        position: &BlockPos,
        player: &Arc<Player>,
        broken: BrokenBlock,
    ) {
        if let Some(capture) = broken.capture {
            let mut items = capture.finish();
            if let Some((old_state, block_entity)) = broken.before {
                let ids: Vec<i32> = items
                    .iter()
                    .map(|item| item.get_entity().entity_id)
                    .collect();
                for item in &items {
                    self.unplaced_entities
                        .insert(item.get_entity().entity_id, item.clone());
                }
                let event = self.plugin_event(|| {
                    crate::plugin::block::block_drop_item::BlockDropItemEvent {
                        world: self.clone(),
                        block_pos: *position,
                        player: player.clone(),
                        old_state,
                        block_entity,
                        items: ids.clone(),
                        cancelled: false,
                    }
                });
                for id in &ids {
                    self.unplaced_entities.remove(id);
                }
                if let Some(event) = event {
                    items.retain(|item| {
                        !event.cancelled && event.items.contains(&item.get_entity().entity_id)
                    });
                }
            }
            if broken.drop_items {
                for item in items {
                    self.spawn_entity(item);
                }
            }
        }
        if broken.exp > 0 && self.level_info.load().game_rules.block_drops {
            crate::entity::experience_orb::ExperienceOrbEntity::spawn(
                self,
                position.to_centered_f64(),
                broken.exp,
            );
        }
    }

    /// Breaks a block on behalf of a non-player only if it still matches the
    /// expected state after the break event. Loot requires a successful write.
    /// The caller emits `GameEvent::BlockDestroy` with its own source.
    pub(crate) fn break_block_if_state(
        self: &Arc<Self>,
        position: &BlockPos,
        expected: BlockStateId,
        flags: BlockFlags,
    ) -> Option<BlockStateId> {
        if !self.is_in_build_limit(*position) {
            return None;
        }
        self.break_block_inner(position, None, flags, Some(expected))
            .map(|broken| broken.state_id)
    }

    #[expect(clippy::too_many_lines)]
    fn break_block_inner(
        self: &Arc<Self>,
        position: &BlockPos,
        cause: Option<&Arc<Player>>,
        flags: BlockFlags,
        expected: Option<BlockStateId>,
    ) -> Option<BrokenBlock> {
        // Vanilla `destroyBlock(pos, drop, breaker, updateLimit)` hands the limit of a shape
        // update to its `setBlock`; kept aside until that write.
        let update_limit = neighbor_updater::take_pending_write_update_limit();
        if let Some(player) = cause
            && self.is_in_spawn_protection(player, position)
        {
            player.send_system_message(&TextComponent::translate_cross(
                pumpkin_data::translation::java::BUILD_SPAWN_PROTECTION,
                pumpkin_data::translation::java::BUILD_SPAWN_PROTECTION,
                [TextComponent::text(player.gameprofile.name.clone())],
            ));
            return None;
        }

        let (broken_block, broken_block_state) = self.get_block_and_state(position);
        if broken_block_state.is_air() || expected.is_some_and(|id| id != broken_block_state.id) {
            return None;
        }

        // A player can be stuck inside a stand-in chunk, so digging stays possible there. But it
        // yields nothing, or its blocks and loot could be collected again after every restart.
        let unsaved = cause.is_some_and(|player| self.warn_unsaved_change(player, position));
        if unsaved && broken_block_state.block_entity_type != u16::MAX {
            return None;
        }

        let mut flags = flags;
        if flags.contains(BlockFlags::SKIP_DROPS)
            && cause.is_some_and(|p| p.gamemode.load() == pumpkin_util::GameMode::Creative)
            && self
                .get_block_entity(position)
                .is_some_and(|entity| entity.drops_for_creative_player())
        {
            flags.remove(BlockFlags::SKIP_DROPS);
        }

        let tool = cause.map(|player| player.inventory().held_item());
        let can_drop = !unsaved && !flags.contains(BlockFlags::SKIP_DROPS);
        // Creative players get no experience even for a block that drops.
        let exp = match (cause, &tool) {
            (Some(player), Some(tool))
                if can_drop && player.gamemode.load() != pumpkin_util::GameMode::Creative =>
            {
                crate::block::block_experience(broken_block, Some(tool))
            }
            _ => 0,
        };
        // As on Paper, a player's break starts with the drops allowed even if there will be none.
        let (mut drop_items, mut exp) = (if cause.is_some() { !unsaved } else { can_drop }, exp);
        if let Some(event) = self.plugin_event(|| {
            BlockBreakEvent::new(cause.cloned(), broken_block, *position, exp, drop_items)
        }) {
            if event.cancelled {
                return None;
            }
            drop_items = event.drop && !unsaved;
            exp = if unsaved { 0 } else { event.exp };
        }

        let drops = drop_items && (can_drop || cause.is_none());
        flags.set(BlockFlags::SKIP_DROPS, !drops);

        let before = (cause.is_some()
            && drop_items
            && self.server.upgrade().is_some_and(|server| {
                server
                    .plugin_manager
                    .has_handlers::<crate::plugin::block::block_drop_item::BlockDropItemEvent>()
            }))
        .then(|| {
            let block_entity = self.get_block_entity(position).map(|entity| {
                let mut nbt = NbtCompound::new();
                entity.write_internal(&mut nbt);
                nbt
            });
            (self.get_block_state_id(position), block_entity)
        });
        let capture = (before.is_some() || (cause.is_some() && !drop_items))
            .then(drop_capture::DropCapture::start);

        // Vanilla `ShulkerBoxBlock.playerWillDestroy`.
        if let Some(player) = cause
            && let Some(entity) = self.get_block_entity(position)
            && entity.as_any().is::<ShulkerBoxBlockEntity>()
        {
            crate::block::blocks::chests::unpack_loot_table(self, &entity, Some(player));
        }

        let broken_block_state =
            crate::block::blocks::decorated_pot::DecoratedPotBlock::player_will_destroy(
                self,
                position,
                broken_block,
                broken_block_state,
                cause,
            );
        let broken_block_state = match cause {
            Some(player) if broken_block == &Block::TRIPWIRE => {
                crate::block::blocks::redstone::tripwire::TripwireBlock::player_will_destroy(
                    self,
                    position,
                    broken_block_state,
                    player,
                )
            }
            _ => broken_block_state,
        };

        if let Some(player) = cause
            && !can_drop
            && pumpkin_data::tag::Taggable::has_tag(
                broken_block,
                &pumpkin_data::tag::Block::MINECRAFT_DOORS,
            )
        {
            crate::block::blocks::doors::prevent_drop_from_bottom_half(
                self,
                position,
                broken_block_state,
                player,
            );
        }

        let committed = if let Some(expected) = expected {
            let replacement = Fluid::fluid_state_of(expected).1.block_state_id;
            let previous = self.write_block_state_if(position, replacement, |id| id == expected)?;
            Some((previous, replacement))
        } else {
            None
        };

        // Vanilla `Level.destroyBlock` (and `Block.playerWillDestroy` for a player): the
        // destruction effect comes before the drops and the write, so it is out even if the
        // write's updates throw.
        let (effect_state, effect_replacement) = committed.unwrap_or_else(|| {
            let current = self.get_block_state_id(position);
            (current, Fluid::fluid_state_of(current).1.block_state_id)
        });
        self.broadcast_destroy_block_particles(position, effect_state, effect_replacement, cause);

        let mut loot = Vec::new();
        if drops {
            let params = crate::world::loot::LootContextParameters {
                world: Some(self),
                tool: tool.clone().filter(|item| !item.is_empty()),
                block_state: Some(broken_block_state),
                position: Some(position.to_f64()),
                killed_by_player: Some(cause.is_some()),
                ..Default::default()
            };
            if cause.is_some() {
                loot = crate::block::collect_loot(self, broken_block, position, &params);
            } else {
                crate::block::drop_loot(self, broken_block, position, true, &params);
            }
        }

        let block_entity = cause
            .filter(|player| player.gamemode.load() != pumpkin_util::GameMode::Creative)
            .filter(|_| broken_block_state.block_entity_type != u16::MAX)
            .and_then(|player| {
                self.get_block_entity(position)
                    .map(|entity| (player, entity))
            });
        neighbor_updater::set_write_update_limit(update_limit);
        let broken_state_id = if let Some((previous, replacement)) = committed {
            self.on_block_state_set(position, previous, replacement, flags)
        } else {
            // Level.destroyBlock: the fluid's legacy block, air when empty.
            let replacement = Fluid::fluid_state_of(self.get_block_state_id(position))
                .1
                .block_state_id;
            self.set_block_state(position, replacement, flags)
        };
        for stack in loot {
            self.drop_stack(position, stack);
        }
        if let Some((player, entity)) = block_entity
            && let Some(tool) = tool
        {
            entity.on_player_destroyed(self, broken_state_id, player, &tool);
        }
        if expected.is_none() {
            self.emit_block_game_event(
                pumpkin_data::game_event::GameEvent::BlockDestroy,
                position,
                broken_state_id,
                cause.map(|player| player.as_ref() as &dyn EntityBase),
            );
        }

        Some(BrokenBlock {
            state_id: broken_state_id,
            drop_items,
            exp,
            before,
            capture,
        })
    }

    pub(crate) fn broadcast_destroy_block_particles(
        &self,
        position: &BlockPos,
        broken_state_id: BlockStateId,
        new_state_id: BlockStateId,
        cause: Option<&Arc<Player>>,
    ) {
        let broken_block = Block::from_state_id(broken_state_id);
        if !broken_block.is_air()
            && broken_state_id != new_state_id
            && broken_block != &Block::FIRE
            && broken_block != &Block::SOUL_FIRE
        {
            // Java predicts its own break effect; Bedrock needs the server event.
            self.sync_world_event_from(
                cause.map(AsRef::as_ref),
                WorldEvent::ParticlesDestroyBlock,
                *position,
                broken_state_id.as_u16().into(),
            );
            let be_packet = CLevelEvent {
                event_id: VarInt(LevelEvent::ParticlesDestroyBlock as i32),
                position: position.to_centered_f64().to_f32_lossy(),
                data: VarInt(BlockState::to_be_network_id(broken_state_id) as i32),
            };
            self.broadcast_to_chunk_bedrock(position.chunk_position(), &be_packet);
        }
    }

    #[must_use]
    pub fn get_block_drops(
        self: &Arc<Self>,
        position: &BlockPos,
        tool: Option<ItemStack>,
        entity: Option<&dyn EntityBase>,
    ) -> Vec<ItemStack> {
        let (block, state) = self.get_block_and_state(position);
        if state.is_air() {
            return Vec::new();
        }
        if state.tool_required()
            && !tool
                .as_ref()
                .is_some_and(|stack| stack.is_correct_for_drops(block))
        {
            return Vec::new();
        }
        let Some(loot_table) = block.loot_table.and_then(|key| self.get_loot_table(key)) else {
            return Vec::new();
        };
        let seed: i64 = rand::random();
        let params = crate::world::loot::LootContextParameters {
            world: Some(self),
            tool: Some(tool.unwrap_or_else(|| ItemStack::EMPTY.clone())),
            block_state: Some(state),
            position: Some(position.to_f64()),
            this_entity: entity,
            ..Default::default()
        };
        let mut items = crate::world::loot::generate_loot_from_handle(&loot_table, seed, &params);
        if !items.is_empty()
            && let Some(block_entity) = self.get_block_entity(position)
        {
            for stack in &mut items {
                if Block::from_item_id(stack.item.id) == Some(block) {
                    block_entity.collect_item_components(stack);
                }
            }
        }
        items
    }

    pub fn break_block_naturally(
        self: &Arc<Self>,
        position: &BlockPos,
        tool: Option<ItemStack>,
        trigger_effect: bool,
        mut flags: BlockFlags,
    ) -> bool {
        let (broken_block, broken_block_state) = self.get_block_and_state(position);
        if broken_block_state.is_air() {
            return false;
        }

        let can_harvest = !broken_block_state.tool_required()
            || tool
                .as_ref()
                .is_none_or(|stack| stack.is_correct_for_drops(broken_block));

        // Level.destroyBlock: the fluid's legacy block, air when empty
        let new_state_id = Fluid::fluid_state_of(broken_block_state.id)
            .1
            .block_state_id;
        // Vanilla `Level.destroyBlock`: the destruction effect first, then the drops and the
        // write.
        if trigger_effect
            && broken_block_state.id != new_state_id
            && broken_block != &Block::FIRE
            && broken_block != &Block::SOUL_FIRE
        {
            let je_packet = CWorldEvent::new(
                WorldEvent::ParticlesDestroyBlock as i32,
                *position,
                broken_block_state.id.as_u16().into(),
                false,
            );
            let be_packet = CLevelEvent {
                event_id: VarInt(LevelEvent::ParticlesDestroyBlock as i32),
                position: position.to_centered_f64().to_f32_lossy(),
                data: VarInt(BlockState::to_be_network_id(broken_block_state.id) as i32),
            };
            self.broadcast_to_chunk_editioned(position.chunk_position(), &je_packet, &be_packet);
        }

        if !flags.contains(BlockFlags::SKIP_DROPS) && can_harvest {
            let params = crate::world::loot::LootContextParameters {
                world: Some(self),
                tool: tool.filter(|item| !item.is_empty()),
                block_state: Some(broken_block_state),
                position: Some(position.to_f64()),
                ..Default::default()
            };
            crate::block::drop_loot(self, broken_block, position, true, &params);
        }

        flags.insert(BlockFlags::SKIP_DROPS);
        let broken_state_id = self.set_block_state(position, new_state_id, flags);
        let broken_block = Block::from_state_id(broken_state_id);

        broken_state_id != new_state_id || !broken_block.is_air()
    }

    #[must_use]
    pub const fn environment_attributes(&self) -> EnvironmentAttributes<'_> {
        EnvironmentAttributes::new(self)
    }

    #[must_use]
    pub fn get_sky_darken(&self) -> i32 {
        let sky_light_level = self.environment_attributes().get_dimension_value_f32(
            pumpkin_data::environment_attribute::EnvironmentAttribute::GameplaySkyLightLevel,
        );
        (15.0 - sky_light_level).clamp(0.0, 15.0) as i32
    }

    #[must_use]
    pub fn is_bright_outside(&self) -> bool {
        !self.dimension.has_fixed_time && self.get_sky_darken() < 4
    }

    #[must_use]
    pub fn is_dark_outside(&self) -> bool {
        !self.dimension.has_fixed_time && !self.is_bright_outside()
    }

    /// Checks if daylight burns undead monsters (`EnvironmentAttributes.MONSTERS_BURN`).
    #[must_use]
    pub fn monsters_burn(&self, pos: &BlockPos) -> bool {
        self.environment_attributes().get_value_bool(
            pumpkin_data::environment_attribute::EnvironmentAttribute::GameplayMonstersBurn,
            pos,
        )
    }

    /// Checks if water evaporates here (`EnvironmentAttributes.WATER_EVAPORATES`).
    #[must_use]
    pub fn water_evaporates(&self, pos: &BlockPos) -> bool {
        self.environment_attributes().get_value_bool(
            pumpkin_data::environment_attribute::EnvironmentAttribute::GameplayWaterEvaporates,
            pos,
        )
    }

    /// Checks if bees should stay inside beehives/nests (`EnvironmentAttributes.BEES_STAY_IN_HIVE`).
    #[must_use]
    pub fn bees_stay_in_hive(&self, pos: &BlockPos) -> bool {
        self.environment_attributes().get_value_bool(
            pumpkin_data::environment_attribute::EnvironmentAttribute::GameplayBeesStayInHive,
            pos,
        )
    }

    /// Checks if a creaking heart is active (`EnvironmentAttributes.CREAKING_ACTIVE`).
    #[must_use]
    pub fn creaking_active(&self, pos: &BlockPos) -> bool {
        self.environment_attributes().get_value_bool(
            pumpkin_data::environment_attribute::EnvironmentAttribute::GameplayCreakingActive,
            pos,
        )
    }

    /// Checks if an eyeblossom flower should be open (`EnvironmentAttributes.EYEBLOSSOM_OPEN`).
    #[must_use]
    pub fn eyeblossom_open(&self, pos: &BlockPos) -> Option<bool> {
        self.environment_attributes().get_value_tri_state(
            pumpkin_data::environment_attribute::EnvironmentAttribute::GameplayEyeblossomOpen,
            pos,
        )
    }

    #[must_use]
    pub fn get_effective_sky_brightness(&self, pos: &BlockPos) -> i32 {
        self.effective_sky_brightness_from(self.get_sky_light_level(pos))
    }

    fn effective_sky_brightness_from(&self, sky_light: u8) -> i32 {
        i32::from(sky_light) - self.get_sky_darken()
    }

    #[must_use]
    pub fn get_sun_angle(&self, pos: &BlockPos) -> f32 {
        let sun_angle_deg = self.environment_attributes().get_value_f32(
            pumpkin_data::environment_attribute::EnvironmentAttribute::VisualSunAngle,
            pos,
        );
        sun_angle_deg * (std::f32::consts::PI / 180.0)
    }

    #[must_use]
    pub fn get_moon_phase(&self) -> MoonPhase {
        self.environment_attributes()
            .get_dimension_value_moon_phase()
    }

    #[must_use]
    pub fn get_moon_brightness(&self, pos: &BlockPos) -> f32 {
        let moon_phase = self.environment_attributes().get_value_moon_phase(pos);
        MOON_BRIGHTNESS_PER_PHASE[usize::from(moon_phase.index())]
    }

    /// Vanilla `isAllowedToEnterPortal`.
    #[must_use]
    pub fn allows_portal_to(&self, world: &Self) -> bool {
        world.dimension != Dimension::THE_NETHER
            || self
                .level_info
                .load()
                .game_rules
                .allow_entering_nether_using_portals
    }

    #[must_use]
    pub fn can_pillager_patrol_spawn(&self, pos: &BlockPos) -> bool {
        self.environment_attributes().get_value_bool(
            pumpkin_data::environment_attribute::EnvironmentAttribute::GameplayCanPillagerPatrolSpawn,
            pos,
        )
    }

    #[must_use]
    pub fn surface_slime_spawn_chance(&self, pos: &BlockPos) -> f32 {
        self.environment_attributes().get_value_f32(
            pumpkin_data::environment_attribute::EnvironmentAttribute::GameplaySurfaceSlimeSpawnChance,
            pos,
        )
    }

    #[must_use]
    pub fn villager_activity(&self, pos: &BlockPos, baby: bool) -> Activity {
        self.environment_attributes().get_value_activity(baby, pos)
    }

    pub fn get_raw_brightness(&self, pos: &BlockPos, sky_darken: u8) -> u8 {
        let sky_light = self.get_sky_light_level(pos).saturating_sub(sky_darken);
        let block_light = self.get_block_light_level(pos).unwrap_or(0);
        sky_light.max(block_light)
    }

    pub fn get_max_local_raw_brightness(&self, pos: &BlockPos) -> u8 {
        self.get_raw_brightness(pos, self.get_sky_darken() as u8)
    }

    /// local brightness through the dimension curve.
    #[must_use]
    pub fn get_light_level_dependent_magic_value(&self, pos: &BlockPos) -> f32 {
        self.light_level_dependent_magic_value_with_sky(pos, self.get_sky_light_level(pos))
    }

    #[must_use]
    pub fn get_pathfinding_cost_from_light_levels(&self, pos: &BlockPos) -> f32 {
        self.get_light_level_dependent_magic_value(pos) - 0.5
    }

    /// [`Self::get_light_level_dependent_magic_value`] for a sky light the caller already read.
    #[must_use]
    pub fn light_level_dependent_magic_value_with_sky(&self, pos: &BlockPos, sky_light: u8) -> f32 {
        let sky_light = sky_light.saturating_sub(self.get_sky_darken() as u8);
        let block_light = self.get_block_light_level(pos).unwrap_or(0);
        brightness::light_level_curve(sky_light.max(block_light), self.dimension.ambient_light)
    }

    pub fn get_block_light_level(&self, position: &BlockPos) -> Option<u8> {
        self.level
            .light_engine
            .get_block_light_level(&self.level, position)
    }

    pub fn get_sky_light_level(&self, position: &BlockPos) -> u8 {
        self.level
            .light_engine
            .get_sky_light_level(&self.level, position)
    }

    #[must_use]
    pub fn can_see_sky(&self, position: &BlockPos) -> bool {
        self.is_within_build_height(position)
            && self.get_sky_light_level(position) >= MAX_LIGHT_LEVEL
    }

    /// [`Self::can_see_sky`] for a sky light the caller already read.
    #[must_use]
    pub const fn can_see_sky_with_light(&self, position: &BlockPos, sky_light: u8) -> bool {
        self.is_within_build_height(position) && sky_light >= MAX_LIGHT_LEVEL
    }

    const fn is_within_build_height(&self, position: &BlockPos) -> bool {
        position.0.y >= self.dimension.min_y
            && position.0.y < self.dimension.min_y + self.dimension.height
    }

    pub fn set_block_light_level(&self, position: &BlockPos, light_level: u8) {
        let _ = self
            .level
            .light_engine
            .set_block_light_level(&self.level, position, light_level);
    }

    pub fn set_sky_light_level(&self, position: &BlockPos, light_level: u8) {
        let _ = self
            .level
            .light_engine
            .set_sky_light_level(&self.level, position, light_level);
    }

    pub fn get_biome(&self, position: &BlockPos) -> &'static Biome {
        let chunk_pos = position.chunk_position();
        if let Some(chunk) = self.level.loaded_chunks.get(&chunk_pos) {
            let id = chunk
                .section
                .get_rough_biome_absolute_y(
                    (position.0.x & 15) as usize,
                    position.0.y,
                    (position.0.z & 15) as usize,
                )
                .unwrap_or(0);
            Biome::from_id(id).unwrap_or(&Biome::PLAINS)
        } else {
            &Biome::PLAINS
        }
    }

    pub fn schedule_block_tick(
        &self,
        block: &Block,
        block_pos: BlockPos,
        delay: impl Into<i32>,
        priority: TickPriority,
    ) {
        self.assert_owned(block_pos.chunk_position(), "schedule_block_tick");
        self.level
            .schedule_block_tick(block, block_pos, delay, priority);
    }

    pub fn schedule_fluid_tick(
        &self,
        fluid: &'static Fluid,
        block_pos: BlockPos,
        delay: impl Into<i32>,
        priority: TickPriority,
    ) {
        self.assert_owned(block_pos.chunk_position(), "schedule_fluid_tick");
        self.level
            .schedule_fluid_tick(fluid, block_pos, delay, priority);
    }

    pub fn is_block_tick_scheduled(&self, block_pos: &BlockPos, block: &Block) -> bool {
        self.level.is_block_tick_scheduled(block_pos, block)
    }

    /// Vanilla `LevelTicks.willTickThisTick`.
    pub fn will_block_tick_this_tick(&self, block_pos: &BlockPos, block: &Block) -> bool {
        self.level.will_block_tick_this_tick(block_pos, block)
    }

    pub fn is_fluid_tick_scheduled(&self, block_pos: &BlockPos, fluid: &Fluid) -> bool {
        self.level.is_fluid_tick_scheduled(block_pos, fluid)
    }

    /// Close container screens for all players who have a container open at the given block position.
    pub fn close_container_screens_at(&self, position: &BlockPos) {
        let players = self.players.load();
        for player in players.iter() {
            if player.open_container_pos.load() == Some(*position) {
                player.close_handled_screen(
                    crate::plugin::player::inventory_close::InventoryCloseReason::CantUse,
                );
            }
        }
    }

    pub fn drop_stack(self: &Arc<Self>, pos: &BlockPos, stack: ItemStack) {
        if stack.is_empty() {
            return;
        }

        let half_height = f64::from(EntityType::ITEM.dimension[1]) / 2.0;
        // TODO: vanilla `popResource` rolls from `level.random`; not seed-reproducible.
        let spawn_pos = {
            let mut r = rand::rng();
            Vector3::new(
                f64::from(pos.0.x) + 0.5 + r.random_range(-0.25..0.25),
                f64::from(pos.0.y) + 0.5 + r.random_range(-0.25..0.25) - half_height,
                f64::from(pos.0.z) + 0.5 + r.random_range(-0.25..0.25),
            )
        };
        self.spawn_item_at(spawn_pos, stack);
    }

    /// Spawns `stack` as an item entity at exactly `spawn_pos`, unless a plugin cancels it.
    pub fn spawn_item_at(self: &Arc<Self>, spawn_pos: Vector3<f64>, stack: ItemStack) {
        if stack.is_empty() {
            return;
        }
        let entity = Entity::new(self.clone(), spawn_pos, &EntityType::ITEM);
        let item_entity = Arc::new(ItemEntity::new(entity, stack));
        self.spawn_entity(item_entity);
    }

    pub fn drop_stack_from_face(
        self: &Arc<Self>,
        pos: &BlockPos,
        face: BlockDirection,
        stack: ItemStack,
    ) {
        if stack.is_empty() {
            return;
        }

        let offset = face.to_offset();
        let step_x = offset.x;
        let step_y = offset.y;
        let step_z = offset.z;

        let half_width = f64::from(EntityType::ITEM.dimension[0]) / 2.0;
        let half_height = f64::from(EntityType::ITEM.dimension[1]) / 2.0;

        let (spawn_pos, velocity) = {
            let mut r = rand::rng();
            let x = f64::from(pos.0.x)
                + 0.5
                + if step_x == 0 {
                    r.random_range(-0.25..0.25)
                } else {
                    f64::from(step_x) * (0.5 + half_width)
                };
            let y = f64::from(pos.0.y)
                + 0.5
                + if step_y == 0 {
                    r.random_range(-0.25..0.25)
                } else {
                    f64::from(step_y) * (0.5 + half_height)
                }
                - half_height;
            let z = f64::from(pos.0.z)
                + 0.5
                + if step_z == 0 {
                    r.random_range(-0.25..0.25)
                } else {
                    f64::from(step_z) * (0.5 + half_width)
                };

            let delta_x = if step_x == 0 {
                r.random_range(-0.1..0.1)
            } else {
                f64::from(step_x) * 0.1
            };
            let delta_y = if step_y == 0 {
                r.random_range(0.0..0.1)
            } else {
                f64::from(step_y) * 0.1 + 0.1
            };
            let delta_z = if step_z == 0 {
                r.random_range(-0.1..0.1)
            } else {
                f64::from(step_z) * 0.1
            };

            (
                Vector3::new(x, y, z),
                Vector3::new(delta_x, delta_y, delta_z),
            )
        };

        let entity = Entity::new(self.clone(), spawn_pos, &EntityType::ITEM);
        let item_entity = Arc::new(ItemEntity::new_with_velocity(entity, stack, velocity, 10));
        self.spawn_entity(item_entity);
    }

    pub fn strike_lightning(self: &Arc<Self>, pos: Vector3<f64>, effect_only: bool) {
        use pumpkin_data::entity::EntityType;
        use uuid::Uuid;
        let server_ref = self.server.upgrade();
        if let Some(server_ref) = server_ref {
            let mut event =
                crate::plugin::api::events::world::lightning_strike::LightningStrikeEvent::new(
                    self.clone(),
                    pos,
                    effect_only,
                );
            event = server_ref.plugin_manager.fire_blocking(&server_ref, event);
            if event.cancelled {
                return;
            }
        }

        let lightning = crate::entity::r#type::from_type(
            &EntityType::LIGHTNING_BOLT,
            pos,
            self,
            Uuid::new_v4(),
        );

        if let Some(bolt) = lightning
            .cast_any()
            .downcast_ref::<crate::entity::lightning::LightningBoltEntity>()
        {
            bolt.set_visual_only(effect_only);
        }

        self.spawn_entity(lightning);
    }

    /* ItemScatterer.java */
    pub fn scatter_inventory(
        self: &Arc<Self>,
        position: &BlockPos,
        inventory: &Arc<dyn Inventory>,
    ) {
        for i in 0..inventory.size() {
            self.scatter_stack(
                f64::from(position.0.x),
                f64::from(position.0.y),
                f64::from(position.0.z),
                inventory.remove_stack(i),
            );
        }
    }
    pub fn scatter_stack(self: &Arc<Self>, x: f64, y: f64, z: f64, mut stack: ItemStack) {
        const TRIANGULAR_DEVIATION: f64 = 0.114_850_001_711_398_36;

        const XZ_MODE: f64 = 0.0;
        const Y_MODE: f64 = 0.2;

        let width = f64::from(EntityType::ITEM.dimension[0]);
        let half_width = width / 2.0;
        let spawn_area = 1.0 - width;

        let mut rng = Xoroshiro::from_seed(get_seed());

        // TODO: Use world random here: world.random.nextDouble()
        let x = rng.next_f64().mul_add(spawn_area, x.floor()) + half_width;
        let y = rng.next_f64().mul_add(spawn_area, y.floor());
        let z = rng.next_f64().mul_add(spawn_area, z.floor()) + half_width;

        while !stack.is_empty() {
            let item = stack.split((rng.next_bounded_i32(21) + 10) as u8);
            let velocity = Vector3::new(
                rng.next_triangular(XZ_MODE, TRIANGULAR_DEVIATION),
                rng.next_triangular(Y_MODE, TRIANGULAR_DEVIATION),
                rng.next_triangular(XZ_MODE, TRIANGULAR_DEVIATION),
            );

            let entity = Entity::new(self.clone(), Vector3::new(x, y, z), &EntityType::ITEM);
            let entity = Arc::new(ItemEntity::new_with_velocity(entity, item, velocity, 10));
            self.spawn_entity(entity);
        }
    }
    /* End ItemScatterer.java */

    pub fn sync_world_event(&self, world_event: WorldEvent, position: BlockPos, data: i32) {
        self.sync_world_event_from(None, world_event, position, data);
    }

    /// Like [`Self::sync_world_event`], but skips `source`, whose client already played it.
    pub fn sync_world_event_from(
        &self,
        source: Option<&Player>,
        world_event: WorldEvent,
        position: BlockPos,
        data: i32,
    ) {
        let packet = CWorldEvent::new(world_event as i32, position, data, false);
        let origin = position.0.to_f64();
        let players = self.players.load();
        let recipients = players.iter().filter(|p| {
            source.is_none_or(|source| source.entity_id() != p.entity_id())
                && p.get_entity().pos.load().squared_distance_to_vec(&origin)
                    < WORLD_EVENT_RANGE * WORLD_EVENT_RANGE
        });
        Self::broadcast_java_players(&packet, recipients);
    }

    /// Sends a world event every player hears when `global_sound_events` is on, and a
    /// normal world event otherwise.
    pub fn sync_global_world_event(&self, world_event: WorldEvent, position: BlockPos, data: i32) {
        if !self.level_info.load().game_rules.global_sound_events {
            self.sync_world_event(world_event, position, data);
            return;
        }
        let Some(server) = self.server.upgrade() else {
            return;
        };
        let center = position.to_centered_f64();
        for player in server.get_all_players() {
            let player_pos = player.get_entity().pos.load();
            // Far players get it 32 blocks away in its direction, other dimensions on themselves.
            let sound_pos = if !std::ptr::eq(player.world().as_ref(), self) {
                player_pos
            } else if player_pos.squared_distance_to_vec(&center) < GLOBAL_EVENT_DISTANCE.powi(2) {
                center
            } else {
                player_pos + (center - player_pos).normalize() * GLOBAL_EVENT_DISTANCE
            };
            let packet = CWorldEvent::new(
                world_event as i32,
                BlockPos::floored_v(sound_pos),
                data,
                true,
            );
            Self::broadcast_java_players(&packet, std::iter::once(&player));
        }
    }

    pub fn set_block_destroy_stage(&self, entity_id: i32, location: BlockPos, stage: i8) {
        let chunk_pos = location.chunk_position();
        let packet = CSetBlockDestroyStage::new(entity_id.into(), location, stage);
        self.broadcast_to_chunk(chunk_pos, &packet);
    }
    #[must_use]
    pub fn is_valid(dest: BlockPos) -> bool {
        Self::is_valid_horizontally(dest) && Self::is_valid_vertically(dest.0.y)
    }
    #[must_use]
    pub fn is_valid_horizontally(dest: BlockPos) -> bool {
        // Note: 30_000_000 is not valid, but -30_000_000 is.
        (-30_000_000..30_000_000).contains(&dest.0.x)
            && (-30_000_000..30_000_000).contains(&dest.0.z)
    }
    #[must_use]
    pub fn is_valid_vertically(y: i32) -> bool {
        // Note: 20_000_000 is not valid, but -20_000_000 is.
        (-20_000_000..20_000_000).contains(&y)
    }
    #[must_use]
    pub fn is_in_build_limit(&self, dest: BlockPos) -> bool {
        self.is_in_height_limit(dest.0.y) && Self::is_valid_horizontally(dest)
    }
    #[must_use]
    pub fn is_in_height_limit(&self, y: i32) -> bool {
        (self.get_bottom_y()..=self.get_top_y()).contains(&y)
    }
    pub const fn get_bottom_y(&self) -> i32 {
        self.dimension.min_y
    }
    pub const fn get_top_y(&self) -> i32 {
        self.dimension.min_y + self.dimension.height - 1
    }
    /// Gets a `Block` from the block registry. Returns `Block::AIR` if the block was not found.
    pub fn get_block(&self, position: &BlockPos) -> &'static Block {
        self.get_block_state_id_if_loaded(position)
            .map_or(&Block::AIR, Block::from_state_id)
    }

    #[must_use]
    pub fn get_block_state_id_if_loaded(&self, position: &BlockPos) -> Option<BlockStateId> {
        if !self.is_in_build_limit(*position) {
            return None;
        }
        if let Some(state_id) = growth::captured_state(self, position) {
            return Some(state_id);
        }

        let (chunk_coordinate, relative) = position.chunk_and_chunk_relative_position();
        self.level.read_chunk_sync(&chunk_coordinate, |chunk| {
            chunk
                .section
                .get_block_absolute_y(relative.x as usize, relative.y, relative.z as usize)
        })?
    }

    #[must_use]
    pub fn get_block_state_if_loaded(&self, position: &BlockPos) -> Option<&'static BlockState> {
        self.get_block_state_id_if_loaded(position)
            .map(BlockState::from_id)
    }

    #[must_use]
    pub fn is_loaded(&self, position: &BlockPos) -> bool {
        self.get_block_state_id_if_loaded(position).is_some()
    }

    /// Whether every chunk touching the block rectangle is loaded.
    #[must_use]
    pub fn has_chunks_at(&self, x0: i32, z0: i32, x1: i32, z1: i32) -> bool {
        (x0 >> 4..=x1 >> 4).all(|chunk_x| {
            (z0 >> 4..=z1 >> 4)
                .all(|chunk_z| self.level.is_chunk_loaded(&Vector2::new(chunk_x, chunk_z)))
        })
    }

    /// Whether `pos` lies in a piece of a generated structure from the `structures` tag.
    #[must_use]
    pub fn has_structure_piece_at(
        &self,
        pos: BlockPos,
        structures: &pumpkin_data::tag::Tag,
    ) -> bool {
        let wanted: Vec<_> = structures
            .0
            .iter()
            .filter_map(|name| pumpkin_data::structures::StructureKeys::from_name(name))
            .collect();
        self.level
            .world_gen
            .load()
            .has_structure_piece_at(pos, &wanted)
    }

    /// A random living player in this world.
    #[must_use]
    pub fn get_random_player(&self) -> Option<Arc<Player>> {
        let players: Vec<_> = self
            .players
            .load()
            .iter()
            .filter(|player| player.living_entity.entity.is_alive())
            .cloned()
            .collect();
        players.choose(&mut rng()).cloned()
    }

    pub fn get_fluid(&self, position: &BlockPos) -> &'static pumpkin_data::fluid::Fluid {
        let id = self.get_block_state_id(position);
        Fluid::of_block_state(id)
    }

    pub fn get_block_and_fluid(
        &self,
        position: &BlockPos,
    ) -> (
        &'static pumpkin_data::Block,
        &'static pumpkin_data::fluid::Fluid,
    ) {
        let id = self.get_block_state_id(position);
        (id.to_block(), Fluid::of_block_state(id))
    }

    pub fn get_fluid_and_fluid_state(&self, position: &BlockPos) -> (&'static Fluid, FluidState) {
        Fluid::fluid_state_of(self.get_block_state_id(position))
    }

    /// Whether the fluid at `position` is in `tag`, with a source counting as the still fluid.
    pub fn fluid_state_has_tag(
        &self,
        position: &BlockPos,
        tag: &'static pumpkin_data::tag::Tag,
    ) -> bool {
        use pumpkin_data::tag::Taggable;
        let (fluid, state) = self.get_fluid_and_fluid_state(position);
        let fluid = if !state.is_source {
            fluid
        } else if fluid.matches_type(&Fluid::WATER) {
            &Fluid::WATER
        } else if fluid.matches_type(&Fluid::LAVA) {
            &Fluid::LAVA
        } else {
            fluid
        };
        fluid.has_tag(tag)
    }

    /// `FluidState#getHeight` includes the full block when the same fluid is above.
    /// Keep `state.height` as the own height used by flow-velocity calculations.
    pub fn get_fluid_height(&self, position: &BlockPos, fluid: &Fluid, state: &FluidState) -> f32 {
        if state.is_empty {
            0.0
        } else if fluid.matches_type(self.get_fluid(&position.up())) {
            1.0
        } else {
            state.height
        }
    }

    pub fn get_block_state_id(&self, position: &BlockPos) -> BlockStateId {
        self.get_block_state_id_if_loaded(position)
            .unwrap_or(Block::AIR.default_state.id)
    }

    /// Gets the `BlockState` from the block registry. Returns Air if the block state was not found.
    pub fn get_block_state(&self, position: &BlockPos) -> &'static BlockState {
        let id = self.get_block_state_id(position);
        BlockState::from_id(id)
    }

    /// Gets the Block + Block state from the Block Registry, Returns Air if the Block state has not been found
    pub fn get_block_and_state(
        &self,
        position: &BlockPos,
    ) -> (&'static Block, &'static BlockState) {
        let id = self.get_block_state_id(position);
        BlockState::from_id_with_block(id)
    }

    /// Gets the Block + state id from the Block Registry, Returns Air if the Block state has not been found
    pub fn get_block_and_state_id(&self, position: &BlockPos) -> (&'static Block, BlockStateId) {
        let id = self.get_block_state_id(position);
        (Block::from_state_id(id), id)
    }

    /// Updates neighboring blocks of a block with a specified source block
    pub fn update_neighbors_at(
        self: &Arc<Self>,
        block_pos: &BlockPos,
        source_block: &Block,
        except: Option<BlockDirection>,
    ) {
        neighbor_updater::update_neighbors_at(self, block_pos, source_block, except);
    }

    /// Updates neighboring blocks of a block
    pub fn update_neighbors(
        self: &Arc<Self>,
        block_pos: &BlockPos,
        except: Option<BlockDirection>,
    ) {
        let source_block = self.get_block(block_pos);
        self.update_neighbors_at(block_pos, source_block, except);
    }

    pub fn update_neighbor(self: &Arc<Self>, neighbor_block_pos: &BlockPos, source_block: &Block) {
        neighbor_updater::update_neighbor(self, neighbor_block_pos, source_block);
    }

    /// Vanilla `max-chained-neighbor-updates` of this world (negative: no limit).
    #[must_use]
    pub fn max_chained_neighbor_updates(&self) -> i32 {
        self.max_chained_neighbor_updates.load(Relaxed)
    }

    /// Sets this world's neighbour-update chain limit; chains that start later use it.
    pub fn set_max_chained_neighbor_updates(&self, limit: i32) {
        self.max_chained_neighbor_updates.store(limit, Relaxed);
    }

    fn execute_neighbor_update(
        self: &Arc<Self>,
        position: &BlockPos,
        source_position: &BlockPos,
        source_block: &Block,
        include_fluid: bool,
    ) {
        let state = self.get_block_state_id(position);
        let block = state.to_block();
        let fluid = include_fluid.then(|| Fluid::of_block_state(state));

        let mut event = crate::plugin::api::events::block::block_physics::BlockPhysicsEvent::new(
            self.clone(),
            *position,
            state,
            *source_position,
        );
        if let Some(server) = self.server.upgrade() {
            event = server.plugin_manager.fire_blocking(&server, event);
        }
        if event.cancelled {
            return;
        }

        if let Some(pumpkin_block) = self.block_registry.get_pumpkin_block(block.id) {
            // Vanilla `SimpleNeighborUpdate.runNext`: the state read when the update runs.
            pumpkin_block.on_neighbor_update(OnNeighborUpdateArgs {
                world: self,
                block,
                state_id: state,
                position,
                source_block,
                notify: false,
            });
        }

        if let Some(fluid) = fluid
            && let Some(pumpkin_fluid) = self.block_registry.get_pumpkin_fluid(fluid.id)
        {
            pumpkin_fluid.on_neighbor_update(self, fluid, position, false);
        }
    }

    /// Vanilla `FullNeighborUpdate.runNext`: `NeighborUpdater.executeUpdate` with the state
    /// captured when the update was submitted. The captured state's block is told (vanilla
    /// `state.handleNeighborChanged`), with that state, even if the block has changed since;
    /// the block's own code decides what a changed block means (`DiodeBlock.neighborChanged`
    /// checks `level.getBlockState(pos).is(this)` first).
    fn execute_full_neighbor_update(
        self: &Arc<Self>,
        position: &BlockPos,
        state_id: BlockStateId,
        source_block: &Block,
    ) {
        let mut event = crate::plugin::api::events::block::block_physics::BlockPhysicsEvent::new(
            self.clone(),
            *position,
            state_id,
            *position,
        );
        if let Some(server) = self.server.upgrade() {
            event = server.plugin_manager.fire_blocking(&server, event);
        }
        if event.cancelled {
            return;
        }
        let block = state_id.to_block();
        if let Some(pumpkin_block) = self.block_registry.get_pumpkin_block(block.id) {
            pumpkin_block.on_neighbor_update(OnNeighborUpdateArgs {
                world: self,
                block,
                state_id,
                position,
                source_block,
                notify: false,
            });
        }
    }

    /// Vanilla `Level.updateNeighbourForOutputSignal`: each comparator beside `pos`, or behind
    /// one redstone conductor, gets a `FullNeighborUpdate` with its state of now.
    pub fn update_neighbour_for_output_signal(
        self: &Arc<Self>,
        pos: &BlockPos,
        changed_block: &Block,
    ) {
        pumpkin_util::lith::stamps::bump_block(pos.0.x, pos.0.y, pos.0.z);
        for direction in BlockDirection::horizontal() {
            let mut relative_pos = pos.offset(direction.to_offset());
            if self.is_loaded(&relative_pos) {
                let state = self.get_block_state(&relative_pos);
                if state.id.to_block() == &Block::COMPARATOR {
                    neighbor_updater::neighbor_changed_with_state(
                        self,
                        &relative_pos,
                        state.id,
                        changed_block,
                    );
                } else if state.is_solid_block() {
                    relative_pos = relative_pos.offset(direction.to_offset());
                    if self.is_loaded(&relative_pos) {
                        let second_state = self.get_block_state(&relative_pos);
                        if second_state.id.to_block() == &Block::COMPARATOR {
                            neighbor_updater::neighbor_changed_with_state(
                                self,
                                &relative_pos,
                                second_state.id,
                                changed_block,
                            );
                        }
                    }
                }
            }
        }
    }

    /// Sends output-signal updates for block entities changed this tick, in list order.
    fn flush_comparator_updates(self: &Arc<Self>, block_entities: &[Arc<dyn BlockEntity>]) {
        for be in block_entities {
            // Vanilla `BlockEntity.setChanged` -> `Level.updateNeighbourForOutputSignal`.
            if !be.is_comparator_dirty() {
                continue;
            }
            be.clear_comparator_dirty();
            let pos = be.get_position();
            // The list is a snapshot, so the chunk may be gone by now.
            if let Some(state_id) = self.get_block_state_id_if_loaded(&pos) {
                self.update_neighbour_for_output_signal(&pos, state_id.to_block());
            }
        }
    }

    pub fn update_from_neighbor_shapes(
        self: &Arc<Self>,
        state_id: BlockStateId,
        pos: &BlockPos,
    ) -> BlockStateId {
        let mut current_state_id = state_id;
        for direction in BlockDirection::abstract_block_update_order() {
            let block = Block::from_state_id(current_state_id);
            let neighbor_pos = pos.offset(direction.to_offset());
            let neighbor_state_id = self.get_block_state_id(&neighbor_pos);
            current_state_id = self.block_registry.get_state_for_neighbor_update(
                self,
                block,
                current_state_id,
                pos,
                direction,
                &neighbor_pos,
                neighbor_state_id,
            );
        }
        current_state_id
    }

    /// Mirrors `ServerLevel.updateNeighboursOnBlockSet(pos, oldState)`.
    pub fn update_neighbours_on_block_set(
        self: &Arc<Self>,
        pos: &BlockPos,
        old_state_id: BlockStateId,
    ) {
        let current_state_id = self.get_block_state_id(pos);
        let current_block = Block::from_state_id(current_state_id);
        let old_block = Block::from_state_id(old_state_id);
        if old_block != current_block {
            self.block_registry.on_state_replaced(
                self,
                old_block,
                pos,
                old_state_id,
                false,
                BlockFlags::NOTIFY_NEIGHBORS,
            );
        }
        self.update_neighbors_at(pos, current_block, None);
        if current_state_id.has_analog_output_signal() {
            self.update_neighbour_for_output_signal(pos, current_block);
        }
    }

    /// Loads custom NBT into the block entity at `pos` while preserving its `id` and coordinates.
    /// Returns `None` if no block entity exists at `pos`, or `Some(changed)` indicating whether
    /// the serialized block-entity fields changed.
    pub fn load_block_entity_nbt(
        self: &Arc<Self>,
        pos: BlockPos,
        tag: &NbtCompound,
    ) -> Option<bool> {
        let existing = self.get_block_entity(&pos)?;
        let mut before = NbtCompound::new();
        existing.write_nbt(&mut before);

        let mut load_nbt = tag.clone();
        load_nbt.put_string("id", existing.resource_location().to_string());
        load_nbt.put_int("x", pos.0.x);
        load_nbt.put_int("y", pos.0.y);
        load_nbt.put_int("z", pos.0.z);
        let reloaded = crate::block::entities::block_entity_from_nbt(&load_nbt)?;

        let mut after = NbtCompound::new();
        reloaded.write_nbt(&mut after);
        let changed = before != after;

        reloaded.set_world(Arc::downgrade(self));
        self.read_block_entity_plugin_data(pos, tag);
        self.add_block_entity(reloaded.clone());
        let full_nbt = self.saved_block_entity_nbt(reloaded.as_ref());
        self.add_block_entity_nbt(pos, &full_nbt);

        reloaded.on_nbt_loaded(self, Some(existing.as_ref()));
        let current_state_id = self.get_block_state_id(&pos);
        self.send_block_updated(&pos, current_state_id, current_state_id);
        if current_state_id.has_analog_output_signal() {
            self.update_neighbour_for_output_signal(&pos, Block::from_state_id(current_state_id));
        }

        Some(changed)
    }

    /// Mirrors `BlockInput.place(level, pos, update)`.
    pub fn place_block_input(
        self: &Arc<Self>,
        pos: &BlockPos,
        input: &crate::command::argument_types::block::BlockInput,
        flags: BlockFlags,
    ) -> bool {
        let mut state_id = if flags.contains(BlockFlags::UPDATE_KNOWN_SHAPE) {
            input.state_id
        } else {
            let shaped = self.update_from_neighbor_shapes(input.state_id, pos);
            if pumpkin_data::block_properties::is_air(shaped) {
                input.state_id
            } else {
                shaped
            }
        };
        state_id = input.overwrite_defined_properties(state_id);

        let replaced_state_id = self.set_block_state(pos, state_id, flags);
        let nbt_affected = input
            .nbt
            .as_ref()
            .is_some_and(|tag| self.load_block_entity_nbt(*pos, tag) == Some(true));

        replaced_state_id != state_id || nbt_affected
    }

    pub fn replace_with_state_for_neighbor_update(
        self: &Arc<Self>,
        block_pos: &BlockPos,
        direction: BlockDirection,
        flags: BlockFlags,
    ) {
        neighbor_updater::update_shape(self, block_pos, direction, flags);
    }

    /// Vanilla `Level.neighborShapeChanged(direction, pos, neighborPos, neighborState, ...)`:
    /// a shape update of `block_pos` from its neighbour in `direction`, whose state is
    /// `neighbor_state_id` (the caller's, not read again).
    pub fn neighbor_shape_changed(
        self: &Arc<Self>,
        block_pos: &BlockPos,
        direction: BlockDirection,
        flags: BlockFlags,
        neighbor_state_id: BlockStateId,
    ) {
        neighbor_updater::update_shape_from(self, block_pos, direction, flags, neighbor_state_id);
    }

    fn execute_shape_update(
        self: &Arc<Self>,
        block_pos: &BlockPos,
        direction: BlockDirection,
        neighbor_pos: &BlockPos,
        neighbor_state_id: BlockStateId,
        flags: BlockFlags,
        update_limit: i32,
    ) {
        let (block, block_state_id) = self.get_block_and_state_id(block_pos);

        if flags.contains(BlockFlags::SKIP_REDSTONE_WIRE_STATE_REPLACEMENT)
            && *block == Block::REDSTONE_WIRE
        {
            return;
        }

        let new_state_id = self.block_registry.get_state_for_neighbor_update(
            self,
            block,
            block_state_id,
            block_pos,
            direction,
            neighbor_pos,
            neighbor_state_id,
        );

        // Vanilla `Block.updateOrDestroy(state, newState, level, pos, flags, updateLimit)`.
        if new_state_id != block_state_id {
            neighbor_updater::write_at_update_limit(update_limit, || {
                if is_air(new_state_id) {
                    self.break_block(
                        block_pos,
                        None,
                        (flags & BlockFlags::SKIP_DROPS) | BlockFlags::NOTIFY_ALL,
                    );
                } else {
                    self.set_block_state(block_pos, new_state_id, flags - BlockFlags::SKIP_DROPS);
                }
            });
        }
    }

    pub fn is_spawning_monsters(&self) -> bool {
        let level_data = self.level_info.load();
        level_data.game_rules.spawn_mobs && level_data.game_rules.spawn_monsters
    }

    /// Returns whether monsters can be spawned in the world
    pub fn should_spawn_monsters(&self) -> bool {
        let level_data = self.level_info.load();
        level_data.game_rules.spawn_mobs
            && level_data.game_rules.spawn_monsters
            && level_data.difficulty != Difficulty::Peaceful
    }

    /// The saved NBT of the block entity at the position, if any.
    pub fn get_block_entity_nbt(&self, block_pos: &BlockPos) -> Option<NbtCompound> {
        self.get_block_entity(block_pos)
            .map(|be| block_entity_nbt(be.as_ref()))
    }

    /// Like [`Self::get_block_entity_nbt`], for a caller already inside `read_chunk_sync`
    /// of the chunk holding `block_pos`. Reading that chunk again could deadlock.
    pub fn get_block_entity_nbt_in_chunk(
        &self,
        chunk: &ChunkData,
        block_pos: &BlockPos,
    ) -> Option<NbtCompound> {
        if let Some(nbt) = self
            .block_entities
            .get(&block_pos.chunk_position())
            .and_then(|m| m.get(block_pos).map(|be| block_entity_nbt(be.as_ref())))
        {
            return Some(nbt);
        }
        chunk
            .pending_block_entities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(block_pos)
            .cloned()
    }

    pub(crate) fn weak_self(&self) -> Option<Weak<Self>> {
        self.server.upgrade().and_then(|server| {
            server
                .worlds
                .load()
                .iter()
                .find(|world| world.uuid == self.uuid)
                .map(Arc::downgrade)
        })
    }

    /// [`Self::block_entity_stamps_from_world`] for a block entity just read from its chunk's
    /// save. In region scope a chunk without an owner yet (loaded without a ticket, before the
    /// router fed it to the regionizer) keeps the world-clock values and records the block
    /// entity; [`Self::adopt_unowned_block_entities`] moves it onto the clock of the region
    /// the router then gives the chunk (S12). `global`: nothing.
    fn block_entity_stamps_from_world_at_load(
        &self,
        entity: &Arc<dyn BlockEntity>,
        chunk: Vector2<i32>,
    ) {
        if self.regions.get().is_some() && self.region_of_chunk(chunk).is_none() {
            let mut records = self
                .unowned_block_entities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Read again under the lock: the router sets the owner before it adopts under the
            // same lock, so a block entity is either recorded before the adoption or converted
            // with the new owner's lag here.
            if self.region_of_chunk(chunk).is_none() {
                records
                    .entry(chunk)
                    .or_default()
                    .push(Arc::downgrade(entity));
                return;
            }
        }
        self.block_entity_stamps_from_world(entity.as_ref(), chunk);
    }

    /// The router gave `chunk` an owner whose clock lags the world clock by `lag` (S12): the
    /// block entities read while the chunk had none move from world-clock values onto it. Runs
    /// under the router lock, so no merge shifts them in between. An unloaded chunk only drops
    /// its records (`lag` = `None`).
    pub(crate) fn adopt_unowned_block_entities(&self, chunk: Vector2<i32>, lag: Option<i64>) {
        let taken = self
            .unowned_block_entities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&chunk);
        let (Some(entities), Some(lag)) = (taken, lag) else {
            return;
        };
        if lag == 0 {
            return;
        }
        let _epoch = self.clock_epoch_read();
        for entity in entities.iter().filter_map(std::sync::Weak::upgrade) {
            entity.shift_stamps(-lag);
        }
    }

    pub fn get_block_entity(&self, block_pos: &BlockPos) -> Option<Arc<dyn BlockEntity>> {
        let chunk_pos = block_pos.chunk_position();
        if crate::server::regions::access::regions_active() {
            // S8: a chain (command, plugin) borrows a block entity's region before it reads or
            // changes it or its inventory; region code and `global` go on at once.
            crate::server::regions::access::borrow_chunk_for_current_chain(self, chunk_pos);
        }
        if let Some(entity) = self
            .block_entities
            .get(&chunk_pos)
            .and_then(|m| m.get(block_pos).cloned())
        {
            return Some(entity);
        }

        let nbt = self
            .level
            .read_chunk_sync(&chunk_pos, |chunk| {
                chunk
                    .pending_block_entities
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(block_pos)
                    .cloned()
            })
            .flatten()?;
        let (entity, mut unread) = nbt.unread_by(|| block_entity_from_nbt(&nbt));
        let entity = entity?;
        // S10 glue: saved stamps are world-clock values (no-op in `global`). Converted and put
        // in the live map under one epoch, so a merge either shifts it or saw the new lag.
        let _epoch = self.clock_epoch_read();
        self.block_entity_stamps_from_world_at_load(&entity, chunk_pos);
        for name in ["PumpkinCustomData", "BukkitValues", "PublicBukkitValues"] {
            unread.child_tags.remove(name);
        }
        let written = block_entity_nbt(entity.as_ref());
        unread.child_tags.retain(|name, _| !written.has(name));
        if let Some(weak) = self.weak_self() {
            entity.set_world(weak);
        }
        // Inside the chunk guard and the lock `remove_block_entity` takes, so the entity cannot
        // outlive its chunk or its block, and two threads waking it get the same one.
        self.level
            .read_chunk_sync(&chunk_pos, |chunk| {
                let pending = chunk
                    .pending_block_entities
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                pending.contains_key(block_pos).then(|| {
                    if !unread.is_empty() {
                        self.unread_block_entity_tags
                            .insert(*block_pos, unread.clone());
                    }
                    self.block_entities
                        .entry(chunk_pos)
                        .or_default()
                        .get_or_insert_with(
                            *block_pos,
                            || self.level.next_sequential_order(),
                            || {
                                if let Some(custom_data) = nbt
                                    .get_compound("PumpkinCustomData")
                                    .or_else(|| nbt.get_compound("BukkitValues"))
                                {
                                    self.custom_block_entity_data
                                        .insert(*block_pos, custom_data.clone());
                                }
                                self.read_block_entity_plugin_data(*block_pos, &nbt);
                                entity.clone()
                            },
                        )
                })
            })
            .flatten()
    }

    fn bedrock_block_entity_data(
        &self,
        state_id: BlockStateId,
        position: BlockPos,
    ) -> Option<NbtCompound> {
        self.get_block_entity(&position)?
            .bedrock_block_actor_data(state_id)
    }

    /// Builds Bedrock block actor tags that are not represented by Java block states alone.
    pub fn bedrock_chunk_block_actors(&self, chunk: &ChunkData) -> Vec<NbtCompound> {
        let chunk_pos = Vector2::new(chunk.x, chunk.z);
        let live_entities: FxHashMap<_, _> = self
            .block_entities
            .get(&chunk_pos)
            .map(|entities| {
                entities
                    .iter()
                    .map(|(position, entity)| (*position, entity.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let pending = chunk
            .pending_block_entities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        live_entities
            .iter()
            .filter_map(|(position, entity)| {
                let relative = position.chunk_relative_position();
                chunk
                    .section
                    .get_block_absolute_y(relative.x as usize, relative.y, relative.z as usize)
                    .and_then(|state_id| {
                        bedrock_chest_block_actor(state_id, *position)
                            .or_else(|| entity.bedrock_block_actor_data(state_id))
                    })
            })
            .chain(
                pending
                    .iter()
                    .filter(|(position, _)| !live_entities.contains_key(position))
                    .filter_map(|(position, nbt)| {
                        let relative = position.chunk_relative_position();
                        let state_id = chunk.section.get_block_absolute_y(
                            relative.x as usize,
                            relative.y,
                            relative.z as usize,
                        )?;
                        bedrock_chest_block_actor(state_id, *position).or_else(|| {
                            block_entity_from_nbt(nbt)?.bedrock_block_actor_data(state_id)
                        })
                    }),
            )
            .collect()
    }

    pub fn add_block_entity(&self, block_entity: Arc<dyn BlockEntity>) {
        if growth::capture_block_entity(self, &block_entity) {
            return;
        }
        if let Some(weak) = self.weak_self() {
            block_entity.set_world(weak);
        }
        let block_pos = block_entity.get_position();
        let chunk_pos = block_pos.chunk_position();
        // A pushed block is there for two ticks. Vanilla sends nothing of it, the clients run the
        // push themselves, and `save_block_entities` writes the live one into a saved chunk.
        let pushed = block_entity.as_any().is::<PistonBlockEntity>();
        let saved_nbt = (!pushed).then(|| self.saved_block_entity_nbt(block_entity.as_ref()));

        if !pushed && let Some(nbt) = block_entity.chunk_data_nbt() {
            let bytes = pumpkin_nbt::Nbt::from(nbt).write_unnamed();
            self.broadcast_to_chunk(
                chunk_pos,
                &CBlockEntityData::new(
                    block_entity.get_position(),
                    VarInt(block_entity.get_id() as i32),
                    bytes.as_ref().into(),
                ),
            );
        }

        let state = self.get_block_state(&block_pos);
        if let Some(data) = bedrock_chest_block_actor(state.id, block_pos)
            .or_else(|| block_entity.bedrock_block_actor_data(state.id))
        {
            self.broadcast_to_chunk_bedrock(chunk_pos, &CBlockActorData::new(block_pos, data));
        }

        self.block_entities
            .entry(chunk_pos)
            .or_default()
            .insert(block_pos, block_entity, || {
                self.level.next_sequential_order()
            });
        // A new or reloaded block entity: sleeping hoppers that look at it look again.
        pumpkin_util::lith::stamps::bump_block(block_pos.0.x, block_pos.0.y, block_pos.0.z);

        if let Some(saved_nbt) = saved_nbt {
            self.add_block_entity_nbt(block_pos, &saved_nbt);
        }
    }

    pub fn add_block_entity_nbt(&self, block_pos: BlockPos, nbt: &NbtCompound) {
        if self
            .level
            .read_chunk_sync(&block_pos.chunk_position(), |chunk| {
                chunk
                    .pending_block_entities
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(block_pos, nbt.clone());
                chunk.mark_dirty(true);
            })
            .is_some()
        {
            self.pending_block_entity_migrations
                .push(block_pos.chunk_position());
        }
    }

    /// Whether `block_entity` is on a block it belongs to. Vanilla ticks no other: its tick reads
    /// the properties of its own block. It is kept, so its items are not lost. Generated structures
    /// leave some (suspicious gravel under another feature), so the log names them for debugging only.
    fn block_entity_fits(&self, block_entity: &dyn BlockEntity) -> bool {
        const MAX_WARNED: usize = 50;

        let position = block_entity.get_position();
        let state = self.get_block_state(&position);
        let id = block_entity.resource_location();
        if crate::block::entities::fits_state(id, state) {
            return true;
        }
        // Once for each block entity, as far as a short list of them goes.
        let mut warned = self
            .misplaced_block_entities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let first = warned.len() < MAX_WARNED && warned.insert(position);
        drop(warned);
        if first {
            debug!(
                "The block entity {id} at {position:?} is on {}, where it does not belong; it does not tick",
                Block::from_state_id(state.id).name
            );
        }
        false
    }

    pub fn remove_block_entity(&self, block_pos: &BlockPos) {
        let chunk_pos = block_pos.chunk_position();
        let remove_live = || {
            self.block_entities
                .get_mut(&chunk_pos)
                .is_some_and(|mut chunk_block_entities| {
                    chunk_block_entities.remove(block_pos).is_some()
                })
        };
        // The NBT copy also serves lazy loading; leaving it revives removed entities. Both go
        // under one lock, so a concurrent `save_block_entities` cannot write the NBT back.
        let removed = self
            .level
            .read_chunk_sync(&chunk_pos, |chunk| {
                let mut pending = chunk
                    .pending_block_entities
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let removed_pending = pending.remove(block_pos).is_some();
                remove_live() || removed_pending
            })
            .unwrap_or_else(remove_live);
        if removed {
            pumpkin_util::lith::stamps::bump_block(block_pos.0.x, block_pos.0.y, block_pos.0.z);
            self.custom_block_entity_data.remove(block_pos);
            self.unread_block_entity_tags.remove(block_pos);
            self.remove_block_entity_plugin_data(block_pos);
            // Drop the chunk's map once its last block entity is gone.
            self.block_entities
                .remove_if(&chunk_pos, |_, entities| entities.is_empty());
            self.level.read_chunk_sync(&chunk_pos, |chunk| {
                chunk.mark_dirty(true);
            });
        }
    }

    fn index_test_instance_pois(&self, chunk_pos: Vector2<i32>) {
        let positions = self
            .level
            .read_chunk_sync(&chunk_pos, |chunk| {
                chunk
                    .pending_block_entities
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                    .filter_map(|(pos, nbt)| {
                        (nbt.get_string("id")
                            == Some(
                                crate::block::entities::test_instance_block::TestInstanceBlockBlockEntity::ID,
                            ))
                        .then_some(*pos)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if positions.is_empty() {
            return;
        }
        let mut poi = self
            .portal_poi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for pos in positions {
            poi.add_poi(pos, PoiType::TestInstance);
        }
    }

    /// Makes the saved block entities of a loaded chunk live. With `lazy_containers`, storage
    /// blocks stay saved data until something asks for them (`get_block_entity`): their items are
    /// not read, and what nobody touched is saved as it was.
    fn migrate_pending_block_entities(&self, chunk_pos: Vector2<i32>) {
        let lazy = pumpkin_util::lith::LAZY_CONTAINERS.on();
        let positions: Vec<BlockPos> = self
            .level
            .read_chunk_sync(&chunk_pos, |chunk| {
                chunk
                    .pending_block_entities
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                    .filter(|(_, nbt)| !(lazy && is_storage_block_entity(nbt)))
                    .map(|(pos, _)| *pos)
                    .collect()
            })
            .unwrap_or_default();
        for pos in positions {
            let already_loaded = self
                .block_entities
                .get(&chunk_pos)
                .is_some_and(|m| m.contains_key(&pos));
            if !already_loaded && let Some(entity) = self.get_block_entity(&pos) {
                self.update_block_entity(&entity);
            }
        }
    }

    /// Makes the storage blocks of a chunk live that `lazy_containers` left as saved data, for
    /// callers that look through the live block entities.
    pub(crate) fn load_lazy_containers(&self, chunk_pos: Vector2<i32>) {
        if !pumpkin_util::lith::LAZY_CONTAINERS.on() {
            return;
        }
        let positions: Vec<BlockPos> = self
            .level
            .read_chunk_sync(&chunk_pos, |chunk| {
                chunk
                    .pending_block_entities
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                    .filter(|(_, nbt)| is_storage_block_entity(nbt))
                    .map(|(pos, _)| *pos)
                    .collect()
            })
            .unwrap_or_default();
        for pos in positions {
            self.get_block_entity(&pos);
        }
    }

    /// `LevelChunk.postProcessGeneration`: lets fluids flow and blocks connect where generation of
    /// a Minecraft chunk could not. Returns false if a neighbour it needs is not loaded yet.
    fn post_process_generation(self: &Arc<Self>, chunk_pos: Vector2<i32>) -> bool {
        // The clients may already have the chunk here.
        const UPDATE_FLAGS: BlockFlags = BlockFlags::FORCE_STATE
            .union(BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK)
            .union(BlockFlags::NOTIFY_LISTENERS);

        let neighbors_loaded = (-1..=1).all(|x| {
            (-1..=1).all(|z| {
                self.level
                    .is_chunk_loaded(&Vector2::new(chunk_pos.x + x, chunk_pos.y + z))
            })
        });
        let sections = self.level.read_chunk_sync(&chunk_pos, |chunk| {
            let mut tags = chunk
                .preserved_tags
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let sections = tags.get_list("PostProcessing")?;
            let is_empty = |section: &pumpkin_nbt::tag::NbtTag| {
                section.extract_list().is_none_or(<[_]>::is_empty)
            };
            if sections.iter().all(is_empty) {
                return None;
            }
            let sections = sections.to_vec();
            if neighbors_loaded {
                let done = vec![pumpkin_nbt::tag::NbtTag::List(Vec::new()); sections.len()];
                tags.put_list("PostProcessing", done);
                chunk.mark_dirty(true);
            }
            Some(sections)
        });
        let Some(sections) = sections.flatten() else {
            return true;
        };
        if !neighbors_loaded {
            return false;
        }
        for (index, section) in sections.iter().enumerate() {
            for offset in section.extract_list().unwrap_or_default() {
                let Some(offset) = offset.extract_short().map(i32::from) else {
                    continue;
                };
                let pos = BlockPos::new(
                    (chunk_pos.x << 4) + (offset & 15),
                    self.dimension.min_y + ((index as i32) << 4) + (offset >> 4 & 15),
                    (chunk_pos.y << 4) + (offset >> 8 & 15),
                );
                let state_id = self.get_block_state_id(&pos);
                let fluid = Fluid::of_block_state(state_id);
                if fluid != &Fluid::EMPTY {
                    self.schedule_fluid_tick(fluid, pos, 0, TickPriority::Normal);
                }
                let block = Block::from_state_id(state_id);
                if block == &Block::WATER {
                    // Water above magma or soul sand becomes a bubble column.
                    crate::block::blocks::bubble_column::on_water_state_changed(
                        self, &pos, state_id,
                    );
                } else if block != &Block::LAVA {
                    let new_state_id = self.update_from_neighbor_shapes(state_id, &pos);
                    if new_state_id != state_id {
                        self.set_block_state(&pos, new_state_id, UPDATE_FLAGS);
                    }
                }
            }
        }
        true
    }

    pub fn update_block_entity(&self, block_entity: &Arc<dyn BlockEntity>) {
        let block_pos = block_entity.get_position();
        let chunk_pos = block_pos.chunk_position();
        pumpkin_util::lith::stamps::bump_block(block_pos.0.x, block_pos.0.y, block_pos.0.z);
        if let Some(nbt) = block_entity.chunk_data_nbt() {
            let bytes = pumpkin_nbt::Nbt::from(nbt).write_unnamed();
            self.broadcast_to_chunk(
                chunk_pos,
                &CBlockEntityData::new(
                    block_entity.get_position(),
                    VarInt(block_entity.get_id() as i32),
                    bytes.as_ref().into(),
                ),
            );
        }
        // The chunk packet reads this copy.
        self.add_block_entity_nbt(
            block_pos,
            &self.saved_block_entity_nbt(block_entity.as_ref()),
        );

        let state = self.get_block_state(&block_pos);
        if let Some(data) = bedrock_chest_block_actor(state.id, block_pos)
            .or_else(|| block_entity.bedrock_block_actor_data(state.id))
        {
            self.broadcast_to_chunk_bedrock(chunk_pos, &CBlockActorData::new(block_pos, data));
        }

        self.level.read_chunk_sync(&chunk_pos, |chunk| {
            chunk.mark_dirty(true);
        });
    }

    #[must_use]
    pub fn intersects_aabb_with_hit(
        from: Vector3<f64>,
        to: Vector3<f64>,
        min: Vector3<f64>,
        max: Vector3<f64>,
    ) -> Option<(f64, BlockDirection, Vector3<f64>)> {
        let dir = to.sub(&from);
        let mut tmin: f64 = 0.0;
        let mut tmax: f64 = 1.0;

        let mut hit_axis = None;
        let mut hit_is_min = false;

        macro_rules! check_axis {
            ($axis:ident, $dir_axis:ident, $min_axis:ident, $max_axis:ident) => {{
                if dir.$dir_axis.abs() < 1e-8 {
                    if from.$dir_axis < min.$min_axis || from.$dir_axis > max.$max_axis {
                        return None;
                    }
                } else {
                    let inv_d = 1.0 / dir.$dir_axis;
                    let t_near = (min.$min_axis - from.$dir_axis) * inv_d;
                    let t_far = (max.$max_axis - from.$dir_axis) * inv_d;

                    let (t_entry, t_exit, is_min_face) = if inv_d >= 0.0 {
                        (t_near, t_far, true)
                    } else {
                        (t_far, t_near, false)
                    };

                    if t_entry > tmin {
                        tmin = t_entry;
                        hit_axis = Some(stringify!($axis));
                        hit_is_min = is_min_face;
                    }
                    tmax = tmax.min(t_exit);
                    if tmax < tmin {
                        return None;
                    }
                }
            }};
        }

        check_axis!(x, x, x, x);
        check_axis!(y, y, y, y);
        check_axis!(z, z, z, z);

        if tmax < 0.0 || tmin > 1.0 {
            return None;
        }

        let direction = match (hit_axis, hit_is_min) {
            (Some("x"), true) => BlockDirection::West,
            (Some("x"), false) => BlockDirection::East,
            (Some("y"), true) => BlockDirection::Down,
            (Some("y"), false) => BlockDirection::Up,
            (Some("z"), true) => BlockDirection::North,
            (Some("z"), false) => BlockDirection::South,
            _ => {
                if dir.y < 0.0 {
                    BlockDirection::Up
                } else if dir.y > 0.0 {
                    BlockDirection::Down
                } else {
                    BlockDirection::North
                }
            }
        };

        let t_hit = tmin.max(0.0);
        let hit_pos = from + dir * t_hit;
        Some((t_hit, direction, hit_pos))
    }

    /// Clips the segment against the outline shapes of `state`. A shapeless block,
    /// air above all, cannot be hit.
    fn clip_outline_shapes(
        state: &BlockState,
        block_pos: &BlockPos,
        from: Vector3<f64>,
        to: Vector3<f64>,
    ) -> Option<(BlockDirection, Vector3<f64>)> {
        let mut closest_hit: Option<(f64, BlockDirection, Vector3<f64>)> = None;

        for shape in state.get_block_outline_shapes_at(block_pos) {
            let world_min = shape.min.add(&block_pos.0.to_f64());
            let world_max = shape.max.add(&block_pos.0.to_f64());

            if let Some((t, dir, hit_pos)) =
                Self::intersects_aabb_with_hit(from, to, world_min, world_max)
                && closest_hit
                    .as_ref()
                    .is_none_or(|(closest_t, _, _)| t < *closest_t)
            {
                closest_hit = Some((t, dir, hit_pos));
            }
        }

        closest_hit.map(|(_, dir, hit_pos)| (dir, hit_pos))
    }

    pub fn ray_outline_check_detailed(
        &self,
        block_pos: &BlockPos,
        from: Vector3<f64>,
        to: Vector3<f64>,
    ) -> Option<(BlockDirection, Vector3<f64>)> {
        Self::clip_outline_shapes(self.get_block_state(block_pos), block_pos, from, to)
    }

    fn ray_outline_check(
        &self,
        block_pos: &BlockPos,
        from: Vector3<f64>,
        to: Vector3<f64>,
    ) -> (bool, Option<BlockDirection>) {
        if let Some((dir, _)) = self.ray_outline_check_detailed(block_pos, from, to) {
            (true, Some(dir))
        } else {
            let state = self.get_block_state(block_pos);
            if state.outline_shapes.is_empty() {
                (true, None)
            } else {
                (false, None)
            }
        }
    }

    /// Traces a ray through the world, testing blocks and fluids according to `context`.
    /// Vanilla: `BlockGetter.clip(ClipContext)`.
    pub fn clip(
        &self,
        context: &pumpkin_world::clip::ClipContext,
    ) -> pumpkin_world::clip::BlockHitResult {
        pumpkin_world::clip::clip(self, context)
    }

    /// Like [`Self::clip`], but a ray leaving the world border stops at it. The flag says whether
    /// the hit is the border rather than a block.
    pub fn clip_including_border(
        &self,
        context: &pumpkin_world::clip::ClipContext,
    ) -> (pumpkin_world::clip::BlockHitResult, bool) {
        let hit = self.clip(context);
        let Ok(border) = self.worldborder.lock() else {
            return (hit, false);
        };
        let from = context.from;
        if !border.is_within_bounds(from.x, from.z, 0.0)
            || border.is_within_bounds(hit.location.x, hit.location.z, 0.0)
        {
            return (hit, false);
        }
        let delta = hit.location - from;
        let location = border.clamp_to_bounds(hit.location);
        let border_hit = pumpkin_world::clip::BlockHitResult::hit(
            location,
            BlockDirection::get_nearest(delta.x, delta.y, delta.z),
            BlockPos::floored(location.x, location.y, location.z),
            false,
        );
        (border_hit, true)
    }

    pub fn ray_trace_block(
        &self,
        start_pos: Vector3<f64>,
        end_pos: Vector3<f64>,
        include_fluids: bool,
    ) -> Option<(BlockPos, BlockDirection, Vector3<f64>)> {
        let fluid = if include_fluids {
            pumpkin_world::clip::ClipFluid::Any
        } else {
            pumpkin_world::clip::ClipFluid::None
        };
        let hit = self.clip(&pumpkin_world::clip::ClipContext::new(
            start_pos,
            end_pos,
            pumpkin_world::clip::ClipBlock::Outline,
            fluid,
        ));
        if hit.is_miss {
            None
        } else {
            Some((hit.block_pos, hit.direction, hit.location))
        }
    }

    pub fn ray_trace_entities(
        &self,
        start: Vector3<f64>,
        end: Vector3<f64>,
    ) -> Vec<(Arc<dyn EntityBase>, Vector3<f64>, f64)> {
        if start == end {
            return Vec::new();
        }

        let min_x = start.x.min(end.x) - 1.0;
        let max_x = start.x.max(end.x) + 1.0;
        let min_y = start.y.min(end.y) - 1.0;
        let max_y = start.y.max(end.y) + 1.0;
        let min_z = start.z.min(end.z) - 1.0;
        let max_z = start.z.max(end.z) + 1.0;
        let ray_box = BoundingBox::new(
            Vector3::new(min_x, min_y, min_z),
            Vector3::new(max_x, max_y, max_z),
        );

        let mut hits = Vec::new();

        // Like `ProjectileUtil.getEntityHitResult`: one `level.getEntities` walk (players among
        // the other entities in section order, then the dragon parts), each box grown by the
        // entity's `getPickRadius`. The stable sort keeps that order between equal distances,
        // where vanilla's strict `<` keeps the first.
        for entity in self.get_entities_and_parts(None, &ray_box, |_| true) {
            let base = entity.get_entity();
            let pick_radius = if base.entity_type == &EntityType::SHULKER_BULLET
                || pumpkin_data::tag::Taggable::has_tag(
                    base.entity_type,
                    &pumpkin_data::tag::EntityType::MINECRAFT_REDIRECTABLE_PROJECTILE,
                ) {
                1.0
            } else {
                0.0
            };
            let bb = base.bounding_box.load().expand_all(pick_radius);
            if let Some((t, _, hit_pos)) =
                Self::intersects_aabb_with_hit(start, end, bb.min, bb.max)
            {
                let distance = (hit_pos - start).length();
                hits.push((entity, hit_pos, distance, t));
            }
        }

        hits.sort_by(|a, b| a.3.partial_cmp(&b.3).unwrap_or(std::cmp::Ordering::Equal));
        hits.into_iter()
            .map(|(ent, hit_pos, dist, _)| (ent, hit_pos, dist))
            .collect()
    }

    /// Returns the closest entity the segment from `start` to `end` hits, or
    /// `None`. Convenience wrapper over [`Self::ray_trace_entities`].
    pub fn ray_trace_entity(
        &self,
        start: Vector3<f64>,
        end: Vector3<f64>,
    ) -> Option<(Arc<dyn EntityBase>, Vector3<f64>, f64)> {
        self.ray_trace_entities(start, end).into_iter().next()
    }

    /// Traces the block grid from `start_pos` to `end_pos` (vanilla
    /// `Block.clip` semantics) and returns the first block the ray actually
    /// passes through whose outline collides and whose `hit_check` returns
    /// true, together with the direction reported for that hit. The start
    /// block is tested like any other; since the ray begins inside it, the
    /// reported direction there is a fallback rather than a true entry face.
    /// Returns `None` when nothing is hit or the ray starts and ends in the
    /// same block.
    pub fn raycast(
        self: &Arc<Self>,
        start_pos: Vector3<f64>,
        end_pos: Vector3<f64>,
        hit_check: impl Fn(&BlockPos, &Arc<Self>) -> bool,
    ) -> Option<(BlockPos, BlockDirection)> {
        if start_pos == end_pos {
            return None;
        }

        let adjust = -1.0e-7f64;
        let to = end_pos.lerp(&start_pos, adjust);
        let from = start_pos.lerp(&end_pos, adjust);

        let mut block = BlockPos::floored(from.x, from.y, from.z);

        if hit_check(&block, self) {
            let (collision, direction) = self.ray_outline_check(&block, from, to);
            if let Some(dir) = direction
                && collision
            {
                return Some((block, dir));
            }
        }

        let difference = to.sub(&from);

        let step = difference.sign();

        let delta = Vector3::new(
            if step.x == 0 {
                f64::MAX
            } else {
                (f64::from(step.x)) / difference.x
            },
            if step.y == 0 {
                f64::MAX
            } else {
                (f64::from(step.y)) / difference.y
            },
            if step.z == 0 {
                f64::MAX
            } else {
                (f64::from(step.z)) / difference.z
            },
        );

        let mut next = Vector3::new(
            delta.x
                * (if step.x > 0 {
                    1.0 - (from.x - from.x.floor())
                } else {
                    from.x - from.x.floor()
                }),
            delta.y
                * (if step.y > 0 {
                    1.0 - (from.y - from.y.floor())
                } else {
                    from.y - from.y.floor()
                }),
            delta.z
                * (if step.z > 0 {
                    1.0 - (from.z - from.z.floor())
                } else {
                    from.z - from.z.floor()
                }),
        );

        while next.x <= 1.0 || next.y <= 1.0 || next.z <= 1.0 {
            let block_direction = match (next.x, next.y, next.z) {
                (x, y, z) if x < y && x < z => {
                    block.0.x += step.x;
                    next.x += delta.x;
                    if step.x > 0 {
                        BlockDirection::West
                    } else {
                        BlockDirection::East
                    }
                }
                (_, y, z) if y < z => {
                    block.0.y += step.y;
                    next.y += delta.y;
                    if step.y > 0 {
                        BlockDirection::Down
                    } else {
                        BlockDirection::Up
                    }
                }
                _ => {
                    block.0.z += step.z;
                    next.z += delta.z;
                    if step.z > 0 {
                        BlockDirection::North
                    } else {
                        BlockDirection::South
                    }
                }
            };

            if hit_check(&block, self) {
                let (collision, direction) = self.ray_outline_check(&block, from, to);
                if collision {
                    if let Some(dir) = direction {
                        return Some((block, dir));
                    }
                    return Some((block, block_direction));
                }
            }
        }

        None
    }

    /// Broadcasts a packet to all players who currently have the target chunk loaded.
    pub fn broadcast_to_chunk<P: ClientPacket>(&self, chunk_pos: Vector2<i32>, packet: &P) {
        let players = self.players.load();

        let recipients = players.iter().filter(|p| {
            p.watched_section
                .load()
                .is_within_distance(chunk_pos.x, chunk_pos.y)
        });

        Self::broadcast_java_players(packet, recipients);
    }

    pub fn broadcast_to_chunk_bedrock<P: BClientPacket>(
        &self,
        chunk_pos: Vector2<i32>,
        packet: &P,
    ) {
        let players = self.players.load();
        let recipients = players.iter().filter_map(|player| {
            if player
                .watched_section
                .load()
                .is_within_distance(chunk_pos.x, chunk_pos.y)
                && let ClientPlatform::Bedrock(client) = player.client.as_ref()
            {
                return Some(client);
            }
            None
        });
        Self::broadcast_bedrock_grouped(packet, recipients);
    }

    pub fn broadcast_to_chunk_editioned<J: ClientPacket, B: BClientPacket>(
        &self,
        chunk_pos: Vector2<i32>,
        je_packet: &J,
        be_packet: &B,
    ) {
        let players = self.players.load();
        let mut java_recipients = Vec::new();
        let mut bedrock_recipients = Vec::new();

        let recipients = players.iter().filter(|p| {
            p.watched_section
                .load()
                .is_within_distance(chunk_pos.x, chunk_pos.y)
        });

        for p in recipients {
            match p.client.as_ref() {
                ClientPlatform::Java(java_client) => java_recipients.push(java_client),
                ClientPlatform::Bedrock(be_client) => bedrock_recipients.push(be_client),
                ClientPlatform::SimulatedPlayer(_) => {}
            }
        }

        Self::broadcast_java_clients(je_packet, java_recipients.into_iter());
        Self::broadcast_bedrock_grouped(be_packet, bedrock_recipients.into_iter());
    }

    /// Broadcasts a packet to chunk watchers, excluding specific players.
    pub fn broadcast_to_chunk_except<P: ClientPacket>(
        &self,
        chunk_pos: Vector2<i32>,
        except: &[uuid::Uuid],
        packet: &P,
    ) {
        let players = self.players.load();

        let recipients = players.iter().filter(|p| {
            if except.contains(&p.get_entity().entity_uuid) {
                return false;
            }
            p.watched_section
                .load()
                .is_within_distance(chunk_pos.x, chunk_pos.y)
        });

        Self::broadcast_java_players(packet, recipients);
    }

    pub fn broadcast_to_chunk_except_editioned<J: ClientPacket, B: BClientPacket>(
        &self,
        chunk_pos: Vector2<i32>,
        except: &[uuid::Uuid],
        je_packet: &J,
        be_packet: &B,
    ) {
        let players = self.players.load();
        let recipients = players.iter().filter(|p| {
            if except.contains(&p.get_entity().entity_uuid) {
                return false;
            }
            p.watched_section
                .load()
                .is_within_distance(chunk_pos.x, chunk_pos.y)
        });

        let mut java_recipients = Vec::new();
        let mut bedrock_recipients = Vec::new();

        for p in recipients {
            match p.client.as_ref() {
                ClientPlatform::Java(java_client) => java_recipients.push(java_client),
                ClientPlatform::Bedrock(be_client) => bedrock_recipients.push(be_client),
                ClientPlatform::SimulatedPlayer(_) => {}
            }
        }

        Self::broadcast_java_clients(je_packet, java_recipients.into_iter());
        Self::broadcast_bedrock_grouped(be_packet, bedrock_recipients.into_iter());
    }

    pub fn emit_game_event(&self, event_key: impl Into<String>, position: Vector3<f64>) {
        self.emit_game_event_with_context(
            event_key,
            position,
            &game_event::GameEventContext {
                source_entity: None,
            },
        );
    }

    pub fn emit_game_event_with_context(
        &self,
        event_key: impl Into<String>,
        position: Vector3<f64>,
        context: &game_event::GameEventContext<'_>,
    ) {
        if let Some((event, position)) = self.allowed_game_event(event_key.into(), position) {
            self.post_game_event(event, position, context);
        }
    }

    /// The event after the plugins have seen it, `None` if one cancelled it.
    fn allowed_game_event(
        &self,
        mut event_key: String,
        mut position: Vector3<f64>,
    ) -> Option<(pumpkin_data::game_event::GameEvent, Vector3<f64>)> {
        if let Some(server) = self.server.upgrade()
            && server.plugin_manager.has_handlers::<GenericGameEvent>()
            && let Some(world) = server
                .worlds
                .load()
                .iter()
                .find(|w| std::ptr::eq(&raw const ***w, self))
        {
            let event = server.plugin_manager.fire_blocking(
                &server,
                GenericGameEvent::new(world.clone(), event_key, position),
            );
            if event.cancelled {
                return None;
            }
            event_key = event.event_key;
            position = event.position;
        }
        Some((
            pumpkin_data::game_event::GameEvent::from_name(&event_key)?,
            position,
        ))
    }

    /// An event about a block in `state`, the affected state of vanilla's context. Wool dampens it.
    pub fn emit_block_game_event(
        &self,
        event: pumpkin_data::game_event::GameEvent,
        position: &BlockPos,
        state: BlockStateId,
        source_entity: Option<&dyn EntityBase>,
    ) {
        self.emit_game_event_at(event, position.to_centered_f64(), state, source_entity);
    }

    pub(crate) fn emit_game_event_at(
        &self,
        event: pumpkin_data::game_event::GameEvent,
        position: Vector3<f64>,
        affected_state: BlockStateId,
        source_entity: Option<&dyn EntityBase>,
    ) {
        let context = game_event::GameEventContext { source_entity };
        let Some((event, position)) = self.allowed_game_event(event.name().to_string(), position)
        else {
            return;
        };
        if !pumpkin_data::tag::Taggable::has_tag(
            affected_state.to_block(),
            &pumpkin_data::tag::Block::MINECRAFT_DAMPENS_VIBRATIONS,
        ) {
            self.post_game_event(event, position, &context);
        }
    }

    pub async fn unload(self: &Arc<Self>) {
        let event =
            crate::plugin::api::events::world::world_load::WorldUnloadEvent::new(self.clone());
        if let Some(server) = self.server.upgrade() {
            server.plugin_manager.fire(&server, event).await;
        }
    }

    async fn save_forced_chunks(&self) {
        let forced_chunks = self
            .forced_chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let folder = self.level.level_folder.dim_folder.clone();
        match tokio::task::spawn_blocking(move || {
            pumpkin_world::world_info::data_files::write_forced_chunks(&folder, forced_chunks)
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => warn!("Failed to save forced chunks: {error}"),
            Err(error) => warn!("Failed to save forced chunks: {error}"),
        }
    }

    pub(crate) async fn save_worldborder(&self) {
        if !self.can_save_worldborder {
            return;
        }
        let mut border = NbtCompound::new();
        self.worldborder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .write_nbt(&mut border);
        let path = world_border_file(&self.level);
        let save = move || {
            update_saved_data(&path, MAXIMUM_SUPPORTED_WORLD_DATA_VERSION, |data| {
                data.child_tags.extend(border.child_tags);
            })
        };
        match tokio::task::spawn_blocking(save).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => error!("Failed to save the world border: {error}"),
            Err(error) => error!("Failed to save the world border: {error}"),
        }
    }

    pub(crate) async fn save_scheduled_functions(&self) {
        if !self.can_save_scheduled_functions {
            return;
        }
        let mut events = NbtCompound::new();
        self.scheduled_functions.write_nbt(&mut events);
        let path = scheduled_functions_file(&self.level);
        let save = move || {
            update_saved_data(&path, MAXIMUM_SUPPORTED_WORLD_DATA_VERSION, |data| {
                data.child_tags.extend(events.child_tags);
            })
        };
        match tokio::task::spawn_blocking(save).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => error!("Failed to save the scheduled functions: {error}"),
            Err(error) => error!("Failed to save the scheduled functions: {error}"),
        }
    }

    pub(crate) async fn save_dragon_fight(&self) {
        if !self.can_save_dragon_fight {
            return;
        }
        let Some(fight) = &self.dragon_fight else {
            return;
        };
        // A copy, because the tick needs the fight while the file is written.
        let fight = fight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let path = dragon_fight_file(&self.level);
        let save = move || {
            update_saved_data(&path, MAXIMUM_SUPPORTED_WORLD_DATA_VERSION, |data| {
                fight.write_nbt(data);
            })
        };
        match tokio::task::spawn_blocking(save).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => error!("Failed to save the dragon fight: {error}"),
            Err(error) => error!("Failed to save the dragon fight: {error}"),
        }
    }

    /// Continues the saved time and weather of this dimension.
    pub(crate) fn load_environment(&self, level_info: &LevelData) {
        let dimension = self.dimension.minecraft_name;
        let clock = match level_info.clocks.get(dimension) {
            Some(clock) => clock.clone(),
            None if dimension == Dimension::THE_END.minecraft_name => DimensionClock::default(),
            // Vanilla has no clock for the Nether. Here it goes on from the overworld's time.
            None => DimensionClock {
                total_ticks: level_info.day_time,
                ..Default::default()
            },
        };
        *self
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            LevelTime::from_clock(&clock, level_info.game_time);
        if dimension == Dimension::OVERWORLD.minecraft_name {
            *self
                .weather
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Weather::from_level_info(level_info);
        }
    }

    /// Puts the time and weather of this dimension into the level data to save.
    pub(crate) fn write_environment(&self, level_info: &mut LevelData) {
        let level_time = self
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let dimension = self.dimension.minecraft_name;
        if dimension == Dimension::OVERWORLD.minecraft_name {
            level_info.game_time = level_time.world_age;
            level_info.day_time = level_time.time_of_day;
            self.weather
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .write_level_info(level_info);
        } else if dimension != Dimension::THE_END.minecraft_name {
            return;
        }
        level_info
            .clocks
            .insert(dimension.to_string(), level_time.to_clock());
    }

    pub async fn save(&self) {
        self.save_with(None).await;
    }

    /// [`Self::save`]; with `entity_chunks`, the entities are those the save cut put into
    /// their chunks ([`Self::snapshot_entities`], region mode, S12), written here.
    pub(crate) async fn save_with(
        &self,
        entity_chunks: Option<Vec<(Vector2<i32>, SyncEntityChunk)>>,
    ) {
        self.save_forced_chunks().await;
        self.save_worldborder().await;
        self.save_scheduled_functions().await;
        self.save_dragon_fight().await;
        self.save_world_plugin_data().await;
        match entity_chunks {
            Some(chunks) => self.level.write_entity_chunks(chunks).await,
            None => self.save_entities().await,
        }

        if let Ok(mut portal_poi) = self.portal_poi.try_lock() {
            let _ = portal_poi.save_all();
        }

        {
            let custom_data = self
                .custom_data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !custom_data.is_empty() {
                let custom_data_path = self
                    .level
                    .level_folder
                    .root_folder
                    .join("pumpkin_custom_data.nbt");
                let nbt = pumpkin_nbt::Nbt::from(custom_data.clone());
                let _ = std::fs::write(custom_data_path, nbt.write());
            }
        }

        self.level
            .should_save
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.level.level_channel.notify();

        let save_event =
            crate::plugin::api::events::world::world_save::WorldSaveEvent::new(self.unique_name());
        if let Some(server) = self.server.upgrade() {
            server.plugin_manager.fire(&server, save_event).await;
        }
    }

    pub fn set_custom_data(&self, namespace: &str, key: &str, value: pumpkin_nbt::tag::NbtTag) {
        let mut custom_data = self
            .custom_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut namespace_data = custom_data
            .child_tags
            .remove(namespace)
            .and_then(|tag| match tag {
                pumpkin_nbt::tag::NbtTag::Compound(compound) => Some(compound),
                _ => None,
            })
            .unwrap_or_default();

        namespace_data.child_tags.insert(key.into(), value);
        custom_data.child_tags.insert(
            namespace.into(),
            pumpkin_nbt::tag::NbtTag::Compound(namespace_data),
        );
    }

    pub fn get_custom_data(&self, namespace: &str, key: &str) -> Option<pumpkin_nbt::tag::NbtTag> {
        let custom_data = self
            .custom_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        custom_data
            .get(namespace)?
            .extract_compound()?
            .get(key)
            .cloned()
    }

    pub fn remove_custom_data(&self, namespace: &str, key: &str) {
        let mut custom_data = self
            .custom_data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let Some(pumpkin_nbt::tag::NbtTag::Compound(mut namespace_data)) =
            custom_data.child_tags.remove(namespace)
        else {
            return;
        };

        namespace_data.child_tags.remove(key);
        if !namespace_data.is_empty() {
            custom_data.child_tags.insert(
                namespace.into(),
                pumpkin_nbt::tag::NbtTag::Compound(namespace_data),
            );
        }
    }

    pub fn has_custom_data(&self, namespace: &str, key: &str) -> bool {
        self.get_custom_data(namespace, key).is_some()
    }

    pub fn set_block_entity_custom_data(
        &self,
        pos: &BlockPos,
        namespace: &str,
        key: &str,
        value: pumpkin_nbt::tag::NbtTag,
    ) {
        self.get_block_entity(pos);
        let mut entry = self.custom_block_entity_data.entry(*pos).or_default();
        let mut namespace_data = entry
            .child_tags
            .remove(namespace)
            .and_then(|tag| match tag {
                pumpkin_nbt::tag::NbtTag::Compound(compound) => Some(compound),
                _ => None,
            })
            .unwrap_or_default();

        namespace_data.child_tags.insert(key.into(), value);
        entry.child_tags.insert(
            namespace.into(),
            pumpkin_nbt::tag::NbtTag::Compound(namespace_data),
        );
    }

    pub fn get_block_entity_custom_data(
        &self,
        pos: &BlockPos,
        namespace: &str,
        key: &str,
    ) -> Option<pumpkin_nbt::tag::NbtTag> {
        self.get_block_entity(pos);
        self.custom_block_entity_data
            .get(pos)?
            .get(namespace)?
            .extract_compound()?
            .get(key)
            .cloned()
    }

    pub fn remove_block_entity_custom_data(&self, pos: &BlockPos, namespace: &str, key: &str) {
        self.get_block_entity(pos);
        if let Some(mut entry) = self.custom_block_entity_data.get_mut(pos) {
            let Some(pumpkin_nbt::tag::NbtTag::Compound(mut namespace_data)) =
                entry.child_tags.remove(namespace)
            else {
                return;
            };

            namespace_data.child_tags.remove(key);
            if !namespace_data.is_empty() {
                entry.child_tags.insert(
                    namespace.into(),
                    pumpkin_nbt::tag::NbtTag::Compound(namespace_data),
                );
            }
        }
    }

    pub fn has_block_entity_custom_data(&self, pos: &BlockPos, namespace: &str, key: &str) -> bool {
        self.get_block_entity_custom_data(pos, namespace, key)
            .is_some()
    }

    pub fn populate_chunk(self: &Arc<Self>, chunk_pos: Vector2<i32>) {
        self.plugin_event(|| {
            crate::plugin::api::events::world::chunk_populate::ChunkPopulateEvent::new(
                self.clone(),
                chunk_pos,
            )
        });
    }

    #[must_use]
    pub fn get_loot_table(&self, key: &str) -> Option<crate::world::loot::LootTableHandle> {
        self.server.upgrade().map_or_else(
            || crate::world::loot::get_loot_table(key),
            |server| server.datapack_manager.get_loot_table(key),
        )
    }

    pub fn generate_loot(&self, loot_table: String) {
        let loot_event =
            crate::plugin::api::events::world::loot_generate::LootGenerateEvent::new(loot_table);
        if let Some(server) = self.server.upgrade() {
            server.plugin_manager.fire_blocking(&server, loot_event);
        }
    }

    pub fn skip_time(&self, skip_amount: i64) {
        let time_event =
            crate::plugin::api::events::world::time_skip::TimeSkipEvent::new(skip_amount);
        if let Some(server) = self.server.upgrade() {
            server.plugin_manager.fire_blocking(&server, time_event);
        }
    }

    /// Fires `RaidTriggerEvent`; false when a plugin cancelled it.
    pub fn trigger_raid(
        self: &Arc<Self>,
        player: &Arc<Player>,
        raid: crate::plugin::api::events::raid::RaidSnapshot,
    ) -> bool {
        let raid_event = crate::plugin::api::events::raid::raid_trigger::RaidTriggerEvent::new(
            self.clone(),
            player.clone(),
            raid,
        );
        self.server.upgrade().is_none_or(|server| {
            !server
                .plugin_manager
                .fire_blocking(&server, raid_event)
                .cancelled
        })
    }

    pub fn spawn_raid_wave(self: &Arc<Self>, wave: u32, pos: BlockPos) {
        let wave_event = crate::plugin::api::events::raid::raid_spawn_wave::RaidSpawnWaveEvent::new(
            self.clone(),
            wave,
            pos,
        );
        if let Some(server) = self.server.upgrade() {
            server.plugin_manager.fire_blocking(&server, wave_event);
        }
    }

    pub fn finish_raid(&self, victory: bool) {
        let raid_event =
            crate::plugin::api::events::raid::raid_finish::RaidFinishEvent::new(victory);
        if let Some(server) = self.server.upgrade() {
            server.plugin_manager.fire_blocking(&server, raid_event);
        }
    }

    pub fn stop_raid(&self, reason: String) {
        let raid_event = crate::plugin::api::events::raid::raid_stop::RaidStopEvent::new(reason);
        if let Some(server) = self.server.upgrade() {
            server.plugin_manager.fire_blocking(&server, raid_event);
        }
    }
}

impl BlockAccessor for World {
    fn get_block(&self, position: &BlockPos) -> &'static Block {
        self.get_block_state_id_if_loaded(position)
            .map_or(&Block::AIR, Block::from_state_id)
    }
    fn get_block_state(&self, position: &BlockPos) -> &'static BlockState {
        self.get_block_state_id_if_loaded(position)
            .map_or(Block::AIR.default_state, BlockState::from_id)
    }

    fn get_block_state_id(&self, position: &BlockPos) -> BlockStateId {
        self.get_block_state_id_if_loaded(position)
            .unwrap_or(Block::AIR.default_state.id)
    }

    fn get_block_and_state(&self, position: &BlockPos) -> (&'static Block, &'static BlockState) {
        let id = self
            .get_block_state_id_if_loaded(position)
            .unwrap_or(Block::AIR.default_state.id);
        BlockState::from_id_with_block(id)
    }

    fn is_face_sturdy_at(&self, position: &BlockPos, face: BlockDirection) -> bool {
        self.face_supports_at(
            position,
            face,
            crate::block::entities::piston::FaceSupport::Full,
        )
    }

    fn is_center_sturdy_at(&self, position: &BlockPos, face: BlockDirection) -> bool {
        self.face_supports_at(
            position,
            face,
            crate::block::entities::piston::FaceSupport::Center,
        )
    }

    fn is_rigid_sturdy_at(&self, position: &BlockPos, face: BlockDirection) -> bool {
        self.face_supports_at(
            position,
            face,
            crate::block::entities::piston::FaceSupport::Rigid,
        )
    }
}

impl World {
    /// sandfix: vanilla `isFaceSturdy` with the shape of the block at `position`; a
    /// `moving_piston` (dynamic shape) reads its block entity
    /// ([`crate::block::entities::piston::PistonBlockEntity::face_supports_at`]).
    fn face_supports_at(
        &self,
        position: &BlockPos,
        face: BlockDirection,
        support: crate::block::entities::piston::FaceSupport,
    ) -> bool {
        use crate::block::entities::piston::{FaceSupport, PistonBlockEntity};
        let (block, state) = self.get_block_and_state(position);
        if block == &Block::MOVING_PISTON {
            return PistonBlockEntity::face_supports_at(self, position, face, support);
        }
        match support {
            FaceSupport::Full => state.is_side_solid(face),
            FaceSupport::Center => state.is_center_solid(face),
            FaceSupport::Rigid => state.is_rigid_supporting(face),
        }
    }
}

fn bedrock_block_breaking_rate(speed: f32) -> i32 {
    (speed.clamp(0.0, 1.0) * f32::from(u16::MAX)) as i32
}

/// Fixed radius-8 spawning footprint around every player that loads chunks,
/// independent of simulation distance.
fn natural_spawn_chunk_count(player_chunks: impl Iterator<Item = Vector2<i32>>) -> i32 {
    let offsets =
        pumpkin_data::chunk_view_lut::get_chebyshev_square(natural_spawner::SPAWN_DISTANCE_CHUNK);
    let mut chunks = FxHashSet::default();
    for center in player_chunks {
        for &(dx, dz) in offsets {
            chunks.insert(center.add_raw(i32::from(dx), i32::from(dz)));
        }
    }
    chunks.len() as i32
}

/// A place in the world's entity list or its player list.
#[derive(Clone, Copy)]
enum LevelSlot {
    Entity(usize),
    Player(usize),
}

/// The entities and players by the order they entered the level (`level_entry`, read once
/// each), equal stamps in list order (stable). Both lists are nearly sorted already, which the
/// sort finds.
fn level_order(entities: &[Arc<dyn EntityBase>], players: &[Arc<Player>]) -> Vec<(u64, LevelSlot)> {
    let mut order: Vec<(u64, LevelSlot)> = Vec::with_capacity(entities.len() + players.len());
    order.extend(entities.iter().enumerate().map(|(index, entity)| {
        (
            entity.get_entity().level_entry.load(Relaxed),
            LevelSlot::Entity(index),
        )
    }));
    order.extend(players.iter().enumerate().map(|(index, player)| {
        (
            player.get_entity().level_entry.load(Relaxed),
            LevelSlot::Player(index),
        )
    }));
    order.sort_by_key(|(stamp, _)| *stamp);
    order
}

/// One entry of [`World::dragon_parts`]: a part and the dragon whose `subEntities` it is.
#[derive(Clone)]
struct DragonPartEntry {
    part: Arc<dyn EntityBase>,
    dragon: std::sync::Weak<dyn EntityBase>,
    dragon_id: i32,
}

impl DragonPartEntry {
    /// Whether the part's dragon is still in the world (no `onTrackingEnd` yet).
    fn dragon_in_world(&self) -> bool {
        self.dragon
            .upgrade()
            .is_some_and(|dragon| !dragon.get_entity().removed.load(Ordering::Acquire))
    }
}

/// [`World::dragon_parts`]: the parts by id, and the key order of vanilla's
/// `Int2ObjectOpenHashMap`.
#[derive(Default)]
struct DragonParts {
    order: pumpkin_util::fastutil_hash::IntKeyOrder,
    parts: HashMap<i32, DragonPartEntry>,
}

impl DragonParts {
    /// Vanilla `onTrackingEnd`: the parts of the dragons that left the world leave the map, in
    /// `subEntities` order (their ids are consecutive). Whether anything left.
    fn prune(&mut self) -> bool {
        let mut gone: Vec<i32> = self
            .parts
            .iter()
            .filter(|(_, entry)| !entry.dragon_in_world())
            .map(|(id, _)| *id)
            .collect();
        gone.sort_unstable();
        for id in &gone {
            self.order.remove(*id);
            self.parts.remove(id);
        }
        !gone.is_empty()
    }

    /// The entries in the map's iteration order.
    fn in_order(&self) -> Vec<DragonPartEntry> {
        self.order
            .iter()
            .filter_map(|id| self.parts.get(&id).cloned())
            .collect()
    }
}

#[derive(Default)]
struct NaturalSpawnChunkCache {
    player_chunks: Vec<Vector2<i32>>,
    count: i32,
}

impl NaturalSpawnChunkCache {
    fn count(&mut self, mut player_chunks: Vec<Vector2<i32>>) -> i32 {
        player_chunks.sort_unstable_by_key(|pos| (pos.x, pos.y));
        player_chunks.dedup();
        if self.player_chunks != player_chunks {
            self.count = natural_spawn_chunk_count(player_chunks.iter().copied());
            self.player_chunks = player_chunks;
        }
        self.count
    }
}

/// Vanilla `ServerChunkCache.tickChunks` gates persistent categories on game
/// time, so daylight changes do not shift the 400-tick schedule.
fn spawn_persistent(world: &World) -> bool {
    world.get_world_age() % 400 == 0
}

fn spawn_list_for_tick(
    world: &World,
    spawn_state: &SpawnState,
    spawn_mobs: bool,
    spawn_enemies: bool,
) -> Vec<&'static MobCategory> {
    let spawn_passives = spawn_persistent(world) && spawn_mobs;
    natural_spawner::get_filtered_spawning_categories(
        spawn_state,
        spawn_mobs,
        spawn_enemies,
        spawn_passives,
    )
}

pub struct WorldPortal(pub Arc<World>);

// Pure Beauty :cap:
impl WorldPortalExt for WorldPortal {
    fn can_place_at(
        &self,
        block: &pumpkin_data::Block,
        state: &BlockState,
        block_accessor: &dyn BlockAccessor,
        block_pos: &BlockPos,
    ) -> bool {
        self.0.block_registry.can_place_at(
            None,
            None,
            block_accessor,
            None,
            block,
            state,
            block_pos,
            None,
            None,
        )
    }

    fn mirror(&self, block: &Block, state_id: BlockStateId, mirror: Mirror) -> &'static BlockState {
        self.0.block_registry.mirror(block, state_id, mirror)
    }

    fn rotate(
        &self,
        block: &Block,
        state_id: BlockStateId,
        rotation: Rotation,
    ) -> &'static BlockState {
        self.0.block_registry.rotate(block, state_id, rotation)
    }

    fn spawn_mobs_for_chunk_generation(
        &self,
        cache: &mut dyn GenerationCache,
        biome: &'static Biome,
        chunk_x: i32,
        chunk_z: i32,
    ) {
        // K3: in region mode the creatures wait for the chunk's owner (`gen_entities`), in
        // one batch with the stage's structure entities, which `ProtoChunk::spawn_mobs` hands
        // out right after them on this thread.
        let chunk = Vector2::new(chunk_x, chunk_z);
        if !self.0.generated_entities_wait(chunk) {
            natural_spawner::spawn_mobs_for_chunk_generation(
                &self.0, cache, biome, chunk_x, chunk_z,
            );
            return;
        }
        let mut waiting = Vec::new();
        natural_spawner::spawn_mobs_for_chunk_generation_with(
            &self.0,
            cache,
            biome,
            chunk_x,
            chunk_z,
            &mut |entity| waiting.push((gen_entities::GenAdd::Fresh, entity)),
        );
        if !waiting.is_empty() {
            self.0.stage_generated_creatures(waiting);
        }
    }

    fn save_block_entities(&self, chunk: &ChunkData, unload: bool) {
        self.0.save_block_entities(chunk, unload);
    }

    fn spawn_structure_entities(&self, entities: Vec<(NbtCompound, &'static Biome)>) {
        // K3: in region mode they wait for the owner of their chunk (`gen_entities`), after the
        // creatures the stage made before them (staged only in region mode).
        let global = self.0.regions.get().is_none();
        let mut generated = self.0.take_staged_creatures();
        if global && !generated.is_empty() {
            self.0.add_generated(std::mem::take(&mut generated));
        }
        generated.reserve(entities.len());
        for (nbt, biome) in entities {
            if let Some(entity) = load_static_entity_from_nbt(&nbt, Vector3::default(), &self.0) {
                if !nbt.has("UUID")
                    && let Some(mob) = entity.get_mob()
                {
                    crate::entity::mob::equipment::equip_mob_on_spawn(
                        &mob.get_mob_entity().living_entity,
                        &self.0,
                    );
                    mob.finalize_spawn_in_biome(biome);
                }
                // No spawn event: a plugin waiting for this chunk would block the generation
                // thread forever. Bukkit does not fire one for world generation either.
                entity.init_data_tracker();
                if global {
                    self.0.add_entity_silent(entity);
                } else {
                    generated.push((gen_entities::GenAdd::Silent, entity));
                }
            }
        }
        if !generated.is_empty() {
            self.0.add_generated(generated);
        }
    }

    fn structure_spawn(
        &self,
        structure: pumpkin_data::structures::StructureKeys,
        bounding_box: &pumpkin_util::math::block_box::BlockBox,
        chunk_x: i32,
        chunk_z: i32,
    ) -> bool {
        self.0
            .fire_structure_spawn(structure, bounding_box, chunk_x, chunk_z)
    }

    fn structure_generate(
        &self,
        structure: pumpkin_data::structures::StructureKeys,
        chunk_box: &pumpkin_util::math::block_box::BlockBox,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Option<pumpkin_world::generation::structure::transform::StructureTransformRequest> {
        self.0.fire_structure_generate(
            true,
            crate::plugin::api::events::world::async_structure_generate::StructureGenerateCause::WorldGeneration,
            structure,
            chunk_box,
            chunk_x,
            chunk_z,
        )
    }

    fn structure_transform(
        &self,
        batch: &mut pumpkin_world::generation::structure::transform::StructureTransformBatch,
    ) {
        self.0.fire_structure_transform(true, batch);
    }
}

struct CubicCurve {
    a: f32,
    b: f32,
    c: f32,
}

impl CubicCurve {
    fn new(v1: f32, v2: f32) -> Self {
        Self {
            a: 3.0 * v1 - 3.0 * v2 + 1.0,
            b: -6.0 * v1 + 3.0 * v2,
            c: 3.0 * v1,
        }
    }

    fn sample(&self, t: f32) -> f32 {
        ((self.a * t + self.b) * t + self.c) * t
    }

    fn sample_gradient(&self, t: f32) -> f32 {
        (3.0 * self.a * t + 2.0 * self.b) * t + self.c
    }
}

/// Calculates the celestial (sun) angle fraction in `[0.0, 1.0]`.
/// Matches vanilla 26.2 `EnvironmentAttributes.SUN_ANGLE` easing with `symmetricCubicBezier(0.362, 0.241)`.
#[must_use]
pub fn calculate_celestial_angle(time_of_day: i64) -> f32 {
    let ticks = time_of_day.rem_euclid(24000);
    let alpha = if ticks < 6000 {
        (ticks + 18000) as f32 / 24000.0
    } else {
        (ticks - 6000) as f32 / 24000.0
    };

    let x_curve = CubicCurve::new(0.362, 0.638);
    let y_curve = CubicCurve::new(0.241, 0.759);

    let mut t = alpha;
    let mut solved = false;
    for _ in 0..4 {
        let error = x_curve.sample(t) - alpha;
        if error.abs() < 1e-5 {
            solved = true;
            break;
        }
        let gradient = x_curve.sample_gradient(t);
        if gradient < 1e-5 {
            break;
        }
        t -= (error / gradient).clamp(-0.25, 0.25);
    }

    if !solved {
        let mut t0 = 0.0f32;
        let mut t1 = 1.0f32;
        for _ in 0..64 {
            if t0 >= t1 {
                break;
            }
            let error = x_curve.sample(t) - alpha;
            if error.abs() < 1e-5 {
                break;
            }
            if error < 0.0 {
                t0 = t;
            } else {
                t1 = t;
            }
            t = f32::midpoint(t1, t0);
        }
    }

    y_curve.sample(t)
}

fn saving_vehicle(entity: &dyn EntityBase) -> Option<Arc<dyn EntityBase>> {
    entity
        .get_entity()
        .get_vehicle()
        .filter(|vehicle| vehicle.get_player().is_none() && !vehicle.get_entity().is_removed())
}

fn is_saved_as_passenger(entity: &dyn EntityBase) -> bool {
    saving_vehicle(entity).is_some()
}

fn saved_chunk_pos(entity: &dyn EntityBase) -> Vector2<i32> {
    saving_vehicle(entity).map_or_else(
        || entity.get_entity().chunk_pos.load(),
        |vehicle| saved_chunk_pos(vehicle.as_ref()),
    )
}

/// Block entities by chunk whose stamps are still world-clock values
/// ([`World::adopt_unowned_block_entities`]).
type UnownedBlockEntities = FxHashMap<Vector2<i32>, Vec<std::sync::Weak<dyn BlockEntity>>>;

/// A world's entities as the final save cut serialized them ([`World::shutdown_entities`]).
pub(crate) struct ShutdownEntities {
    groups: FxHashMap<Vector2<i32>, Vec<NbtCompound>>,
    chunks: Vec<Vector2<i32>>,
    strays: FxHashSet<uuid::Uuid>,
}

/// The save records of `entities` by the chunk they stand in (the in-memory half of
/// `World::save_entities_by_chunk`). Entities in a chunk `skip` names are left out.
fn entity_records_by_chunk(
    entities: &[Arc<dyn EntityBase>],
    skip: &dyn Fn(Vector2<i32>) -> bool,
) -> FxHashMap<Vector2<i32>, Vec<NbtCompound>> {
    let mut groups: FxHashMap<Vector2<i32>, Vec<NbtCompound>> = FxHashMap::default();
    for entity in entities {
        let base_entity = entity.get_entity();
        if base_entity.is_removed() || is_saved_as_passenger(entity.as_ref()) {
            continue;
        }
        let pos = base_entity.chunk_pos.load();
        if skip(pos) {
            continue;
        }
        let mut nbt = NbtCompound::new();
        entity.write_nbt(&mut nbt);
        groups.entry(pos).or_default().push(nbt);
    }
    groups
}

/// Drops the riders in `moved` from the `Passengers` of `record`, at any depth. Returns
/// whether the record changed ([`World::drop_moved_records`]).
fn drop_moved_riders(record: &mut NbtCompound, moved: &FxHashSet<uuid::Uuid>) -> bool {
    use pumpkin_nbt::tag::NbtTag;
    let Some(riders) = record.get_list("Passengers") else {
        return false;
    };
    let mut changed = false;
    let mut kept = Vec::with_capacity(riders.len());
    for rider in riders {
        match rider {
            NbtTag::Compound(rider) => {
                if rider
                    .get_uuid("UUID")
                    .is_some_and(|uuid| moved.contains(&uuid))
                {
                    changed = true;
                    continue;
                }
                let mut rider = rider.clone();
                changed |= drop_moved_riders(&mut rider, moved);
                kept.push(NbtTag::Compound(rider));
            }
            other => kept.push(other.clone()),
        }
    }
    if changed {
        record.put_list("Passengers", kept);
    }
    changed
}

/// A live chunk's records were already spawned, so `fresh` replaces them. Otherwise the
/// records are the only copy of unspawned entities, so they stay and are only replaced by UUID.
/// Returns whether the records changed.
fn merge_entity_records(data: &mut Vec<NbtCompound>, live: bool, fresh: Vec<NbtCompound>) -> bool {
    if live {
        let changed = *data != fresh;
        *data = fresh;
        return changed;
    }

    let changed = !fresh.is_empty();
    for record in fresh {
        if let Some(uuid) = record.get_uuid("UUID") {
            data.retain(|existing| existing.get_uuid("UUID") != Some(uuid));
        }
        data.push(record);
    }
    changed
}

fn block_entity_nbt(block_entity: &dyn BlockEntity) -> NbtCompound {
    let mut nbt = NbtCompound::new();
    block_entity.write_internal(&mut nbt);
    nbt
}

fn unique_world_name(folder: &str, dimension: &str, shares_folder: bool) -> String {
    if !shares_folder {
        return folder.to_owned();
    }
    let dimension = dimension.strip_prefix("minecraft:").unwrap_or(dimension);
    let suffix = match dimension {
        "overworld" => return folder.to_owned(),
        "the_nether" => "nether".to_owned(),
        other => other.replace([':', '/'], "_"),
    };
    format!("{folder}_{suffix}")
}

#[cfg(test)]
mod tests {
    /// Issue 4177: all dimensions of a save had the same name and id.
    #[test]
    fn dimensions_of_the_main_save_have_their_own_names() {
        use super::unique_world_name;
        assert_eq!(
            unique_world_name("world", "minecraft:overworld", false),
            "world"
        );
        assert_eq!(
            unique_world_name("world", "minecraft:the_nether", true),
            "world_nether"
        );
        assert_eq!(
            unique_world_name("world", "minecraft:the_end", true),
            "world_the_end"
        );
        assert_eq!(
            unique_world_name("arena", "minecraft:the_nether", false),
            "arena"
        );
        assert_eq!(
            unique_world_name("world", "mine:deep", true),
            "world_mine_deep"
        );
    }

    use pumpkin_data::{
        Block,
        block_properties::{ChestLikeProperties, ChestType, HorizontalFacing},
    };
    use pumpkin_nbt::compound::NbtCompound;
    use pumpkin_util::math::position::BlockPos;
    use pumpkin_util::math::vector2::Vector2;
    use uuid::Uuid;

    use super::{
        NaturalSpawnChunkCache, bedrock_block_breaking_rate, bedrock_chest_block_actor,
        merge_entity_records, natural_spawn_chunk_count, spawn_list_for_tick,
    };

    fn force_test_chunk(world: &super::World) {
        let chunk = Vector2::new(0, 0);
        world.level.loaded_chunks.insert(
            chunk,
            pumpkin_world::chunk::ChunkData::empty_sync(chunk.x, chunk.y),
        );
        world
            .forced_chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(chunk);
    }

    #[tokio::test]
    async fn mounted_wither_ticks_in_peaceful_only_if_its_vehicle_goes_first()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::{
            Entity, EntityBase, ai::test_support, boss::wither::WitherEntity, r#type::from_type,
        };
        use pumpkin_data::{dimension::Dimension, entity::EntityType};
        use pumpkin_util::{Difficulty, math::vector3::Vector3};
        use std::{sync::Arc, sync::atomic::Ordering::Relaxed};

        let folder = tempfile::tempdir()?;
        let server = test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        force_test_chunk(&world);
        let position = Vector3::new(8.5, 194.0, 8.5);

        for vehicle_first in [true, false] {
            world.set_difficulty(Difficulty::Normal);
            let boat = from_type(&EntityType::OAK_BOAT, position, &world, Uuid::new_v4());
            let wither =
                WitherEntity::new(Entity::new(world.clone(), position, &EntityType::WITHER));
            wither.set_invulnerable_ticks(1);
            let passenger: Arc<dyn EntityBase> = wither.clone();
            let entrants = if vehicle_first {
                [&boat, &passenger]
            } else {
                [&passenger, &boat]
            };
            for entrant in entrants {
                assert!(world.spawn_entity(entrant.clone()));
            }
            assert!(
                boat.get_entity()
                    .add_passenger_forced(boat.clone(), passenger)
            );

            world.set_difficulty(Difficulty::Peaceful);
            server.tick();

            let base = wither.get_entity();
            assert_eq!(
                wither.get_invulnerable_ticks(),
                i32::from(!vehicle_first),
                "the Wither should finish charging only when its vehicle ticks first"
            );
            assert_eq!(
                base.tick_count.load(Relaxed),
                if vehicle_first { 2 } else { 1 }
            );
            assert!(world.get_entity_by_id(base.entity_id).is_none());
            world.remove_entity(boat.as_ref());
        }
        server.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn passenger_of_a_player_ticks_once_with_or_without_a_root_vehicle()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::{EntityBase, ai::test_support, r#type::from_type};
        use pumpkin_data::{dimension::Dimension, entity::EntityType};
        use pumpkin_util::math::vector3::Vector3;
        use std::{sync::Arc, sync::atomic::Ordering::Relaxed};

        let folder = tempfile::tempdir()?;
        let server = test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        force_test_chunk(&world);
        let position = Vector3::new(8.5, 194.0, 8.5);
        let (player, _peer) = test_support::java_sound_recipient(&server, &world, "Notch")?;
        player.get_entity().set_pos(position);
        let player_vehicle: Arc<dyn EntityBase> = player.clone();
        let passenger = from_type(&EntityType::MARKER, position, &world, Uuid::new_v4());
        assert!(world.spawn_entity(passenger.clone()));
        assert!(
            player
                .get_entity()
                .add_passenger(player_vehicle.clone(), passenger.clone())
        );

        server.tick();
        assert_eq!(passenger.get_entity().tick_count.load(Relaxed), 1);

        let boat = from_type(&EntityType::OAK_BOAT, position, &world, Uuid::new_v4());
        assert!(world.spawn_entity(boat.clone()));
        assert!(
            boat.get_entity()
                .add_passenger(boat.clone(), player_vehicle)
        );
        server.tick();
        assert_eq!(passenger.get_entity().tick_count.load(Relaxed), 2);

        server.shutdown().await;
        Ok(())
    }

    /// What a player put into a container has to be in the chunk when it is written,
    /// even if no packet was ever sent for that container.
    #[tokio::test]
    async fn live_block_entities_are_written_back_before_their_chunk_is_saved()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{BlockEntity, Dirtiable, block_entity_from_nbt};
        use crate::entity::ai::test_support;
        use pumpkin_data::{item::Item, item_stack::ItemStack};

        let folder = tempfile::tempdir()?;
        let world = test_support::world(&folder);
        force_test_chunk(&world);
        let chunk_pos = Vector2::new(0, 0);
        let chunk = world
            .level
            .read_chunk_sync(&chunk_pos, std::clone::Clone::clone)
            .ok_or("chunk is loaded")?;

        let position = BlockPos::new(3, 100, 3);
        let mut nbt = NbtCompound::new();
        nbt.put_string("id", "minecraft:shulker_box".to_string());
        nbt.put_int("x", 3);
        nbt.put_int("y", 100);
        nbt.put_int("z", 3);
        world.add_block_entity(block_entity_from_nbt(&nbt).ok_or("shulker box")?);
        chunk.mark_dirty(false);

        world
            .get_block_entity(&position)
            .and_then(BlockEntity::get_inventory)
            .ok_or("shulker box inventory")?
            .set_stack(0, ItemStack::new(5, &Item::DIAMOND));
        world.save_block_entities(&chunk, true);

        assert!(chunk.is_dirty());
        assert!(!world.block_entities.contains_key(&chunk_pos));
        let inventory = world
            .get_block_entity(&position)
            .and_then(BlockEntity::get_inventory)
            .ok_or("saved shulker box inventory")?;
        assert_eq!(inventory.get_stack(0).item_count, 5);

        world.remove_block_entity(&position);
        world.save_block_entities(&chunk, true);
        assert!(world.get_block_entity(&position).is_none());
        Ok(())
    }

    fn record(uuid: Option<Uuid>, id: &str) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        nbt.put_string("id", id.to_string());
        if let Some(uuid) = uuid {
            nbt.put_uuid("UUID", uuid);
        }
        nbt
    }

    fn ids(data: &[NbtCompound]) -> Vec<&str> {
        data.iter()
            .filter_map(|record| record.get_string("id"))
            .collect()
    }

    #[test]
    fn merge_entity_records_replaces_everything_in_a_live_chunk() {
        let stale = Uuid::from_u128(1);
        let fresh = Uuid::from_u128(2);
        let mut data = vec![record(Some(stale), "minecraft:piglin")];

        merge_entity_records(
            &mut data,
            true,
            vec![record(Some(fresh), "minecraft:zombie")],
        );

        assert_eq!(ids(&data), ["minecraft:zombie"]);
        assert_eq!(data[0].get_uuid("UUID"), Some(fresh));
    }

    #[test]
    fn merge_entity_records_empties_a_live_chunk_with_no_entities_left() {
        let mut data = vec![
            record(Some(Uuid::from_u128(1)), "minecraft:piglin"),
            record(Some(Uuid::from_u128(2)), "minecraft:zombie"),
        ];

        merge_entity_records(&mut data, true, Vec::new());

        assert!(data.is_empty());
    }

    #[test]
    fn merge_entity_records_keeps_unspawned_records_of_a_dormant_chunk() {
        let dormant = Uuid::from_u128(1);
        let mut data = vec![record(Some(dormant), "minecraft:piglin")];

        merge_entity_records(
            &mut data,
            false,
            vec![record(Some(Uuid::from_u128(2)), "minecraft:zombie")],
        );

        assert_eq!(ids(&data), ["minecraft:piglin", "minecraft:zombie"]);
    }

    #[test]
    fn merge_entity_records_replaces_a_same_uuid_record_of_a_dormant_chunk() {
        let shared = Uuid::from_u128(1);
        let mut data = vec![
            record(Some(shared), "minecraft:piglin"),
            record(Some(Uuid::from_u128(2)), "minecraft:zombie"),
        ];

        merge_entity_records(
            &mut data,
            false,
            vec![record(Some(shared), "minecraft:hoglin")],
        );

        assert_eq!(ids(&data), ["minecraft:zombie", "minecraft:hoglin"]);
        assert_eq!(
            data.iter()
                .filter(|r| r.get_uuid("UUID") == Some(shared))
                .count(),
            1
        );
    }

    #[test]
    fn merge_entity_records_never_matches_a_record_without_a_uuid() {
        let mut data = vec![record(None, "minecraft:piglin")];

        merge_entity_records(&mut data, false, vec![record(None, "minecraft:zombie")]);

        assert_eq!(ids(&data), ["minecraft:piglin", "minecraft:zombie"]);
    }

    #[test]
    fn merge_entity_records_is_idempotent_on_a_dormant_chunk() {
        let uuid = Uuid::from_u128(1);
        let mut data = Vec::new();

        for _ in 0..3 {
            merge_entity_records(
                &mut data,
                false,
                vec![record(Some(uuid), "minecraft:piglin")],
            );
        }

        assert_eq!(ids(&data), ["minecraft:piglin"]);
    }

    #[test]
    fn a_shapeless_block_never_stops_a_ray() {
        // The ray always starts inside a block, usually air, and that block must not
        // count as a hit or every raycast would stop where it began.
        let pos = BlockPos::new(10, 64, 10);
        let from = pumpkin_util::math::vector3::Vector3::new(10.5, 64.5, 10.5);
        let to = pumpkin_util::math::vector3::Vector3::new(20.5, 64.5, 10.5);

        assert!(
            super::World::clip_outline_shapes(Block::AIR.default_state, &pos, from, to).is_none()
        );
        assert!(
            super::World::clip_outline_shapes(Block::STONE.default_state, &pos, from, to).is_some()
        );
    }

    #[test]
    fn bedrock_block_breaking_rate_uses_progress_per_tick() {
        assert_eq!(bedrock_block_breaking_rate(0.0), 0);
        assert_eq!(bedrock_block_breaking_rate(1.0 / 30.0), 2_184);
        assert_eq!(bedrock_block_breaking_rate(1.0), 65_535);
    }

    #[test]
    fn bedrock_double_chest_block_actor_identifies_pair_and_lead() {
        let position = BlockPos::new(5, 64, 7);
        let properties = ChestLikeProperties {
            facing: HorizontalFacing::North,
            r#type: ChestType::Right,
            waterlogged: false,
        };
        let actor =
            bedrock_chest_block_actor(properties.to_state_id(&Block::CHEST), position).unwrap();

        assert_eq!(actor.get_int("pairx"), Some(4));
        assert_eq!(actor.get_int("pairz"), Some(7));
        assert_eq!(actor.get_bool("pairlead"), Some(true));
    }

    #[test]
    fn game_rules_registry() {
        use pumpkin_data::game_rules::{GameRule, GameRuleRegistry, GameRuleValue};

        let mut registry = GameRuleRegistry::default();
        match registry.get(&GameRule::KeepInventory) {
            GameRuleValue::Bool(v) => assert!(!v),
            GameRuleValue::Int(_) => panic!("expected bool"),
        }

        match registry.get_mut(&GameRule::KeepInventory) {
            GameRuleValue::Bool(v) => *v = true,
            GameRuleValue::Int(_) => panic!("expected bool"),
        }

        match registry.get(&GameRule::KeepInventory) {
            GameRuleValue::Bool(v) => assert!(v),
            GameRuleValue::Int(_) => panic!("expected bool"),
        }

        match registry.get(&GameRule::RandomTickSpeed) {
            GameRuleValue::Int(v) => assert_eq!(*v, 3),
            GameRuleValue::Bool(_) => panic!("expected int"),
        }

        match registry.get_mut(&GameRule::RandomTickSpeed) {
            GameRuleValue::Int(v) => *v = 20,
            GameRuleValue::Bool(_) => panic!("expected int"),
        }

        match registry.get(&GameRule::RandomTickSpeed) {
            GameRuleValue::Int(v) => assert_eq!(*v, 20),
            GameRuleValue::Bool(_) => panic!("expected int"),
        }
    }

    #[tokio::test]
    async fn listener_collision_changes_in_ticking_chunks_invalidate_nearby_routes()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::{
            Entity,
            ai::{
                pathfinder::{Navigator, node::Node, path::Path},
                test_support::world,
            },
            passive::cow::CowEntity,
        };
        use pumpkin_data::entity::EntityType;
        use pumpkin_util::math::{vector2::Vector2, vector3::Vector3};
        use pumpkin_world::{chunk::ChunkData, world::BlockFlags};
        use std::sync::Arc;

        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        world
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .world_age = 21;
        let chunk = Vector2::new(0, 0);
        world
            .level
            .loaded_chunks
            .insert(chunk, ChunkData::empty_sync(0, 0));
        let cow = CowEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.5, 64.0, 0.5),
            &EntityType::COW,
        ));
        cow.mob_entity.set_no_ai(true);
        let mut route = Path::new(
            vec![
                Node::new(BlockPos::new(0, 64, 0)),
                Node::new(BlockPos::new(4, 64, 0)),
                Node::new(BlockPos::new(8, 64, 0)),
            ],
            BlockPos::new(8, 64, 0),
            true,
        );
        route.set_next_node_index(1);
        {
            let mut nav = cow
                .mob_entity
                .navigator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *nav = Navigator::flying();
            nav.move_to_path(Some(route), 1.0, &cow.mob_entity.living_entity)
        };
        world.entities.store(Arc::new(vec![cow.clone()]));
        let next_node_index = || {
            cow.mob_entity
                .navigator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_path()
                .map(Path::get_next_node_index)
        };
        let near = BlockPos::new(4, 64, 0);
        let flags = BlockFlags::NOTIFY_LISTENERS
            | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK
            | BlockFlags::UPDATE_KNOWN_SHAPE;
        world.set_block_state(&near, Block::STONE.default_state.id, flags);
        assert_eq!(next_node_index(), Some(1));
        world
            .forced_chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(chunk);
        world.update_active_chunks();
        world.set_block_state(&near, Block::DIRT.default_state.id, flags);
        world.set_block_state(
            &near,
            Block::AIR.default_state.id,
            flags & !BlockFlags::NOTIFY_LISTENERS,
        );
        world.set_block_state(
            &BlockPos::new(15, 64, 0),
            Block::STONE.default_state.id,
            flags,
        );
        assert_eq!(next_node_index(), Some(1));
        world.set_block_state(&near, Block::STONE.default_state.id, flags);
        let index = next_node_index();
        world.level.shutdown().await;
        assert_eq!(index, Some(0));
        assert!(cow.mob_entity.is_no_ai());
        Ok(())
    }
    #[tokio::test]
    async fn repeated_entity_unload_preserves_saved_records()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::{
            Entity, EntityBase, ai::test_support::world as test_world, passive::cow::CowEntity,
        };
        use pumpkin_data::entity::EntityType;
        use pumpkin_util::math::{vector2::Vector2, vector3::Vector3};
        use std::sync::Arc;

        let folder = tempfile::tempdir()?;
        let world = test_world(&folder);
        let pos = Vector2::new(0, 0);
        world.level.mark_chunks_as_newly_watched(&[pos]);
        let chunk = world.level.get_entity_chunk(pos).await;
        assert!(world.activate_entity_chunk(&chunk).is_some());
        let cow = CowEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.5, 64.0, 0.5),
            &EntityType::COW,
        ));
        let uuid = cow.get_entity().entity_uuid;
        world.entities.store(Arc::new(vec![cow]));

        let unwatched = world.level.mark_chunks_as_not_watched([pos]);
        assert_eq!(unwatched, [pos]);
        world.remove_entities_in_chunks(&unwatched).await;
        world.level.clean_entity_chunks(&unwatched);

        // The writer cannot evict the chunk before this synchronous sweep.
        let cached = world.level.clean_memory();
        assert!(cached.contains(&pos));
        world.remove_entities_in_chunks(&cached).await;
        world.level.clean_entity_chunks(&cached);
        world.level.shutdown().await;

        let reopened = test_world(&folder);
        let saved = reopened.level.get_entity_chunk(pos).await;
        let preserved = {
            let records = saved
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            matches!(&records[..], [record] if record.get_uuid("UUID") == Some(uuid))
        };
        reopened.level.shutdown().await;

        assert!(preserved);
        Ok(())
    }

    #[tokio::test]
    async fn removal_clears_brain_memories_after_unload_serialization()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::{
            Entity, EntityBase, RemovalReason,
            ai::{
                brain::memory::{GlobalPos, types},
                test_support::world,
            },
            passive::cow::CowEntity,
        };
        use pumpkin_data::{dimension::Dimension, entity::EntityType};
        use pumpkin_util::math::{vector2::Vector2, vector3::Vector3};
        use std::sync::Arc;
        for unload in [false, true] {
            let folder = tempfile::tempdir()?;
            let world = world(&folder);
            let cow = CowEntity::new(Entity::new(
                world.clone(),
                Vector3::new(0.5, 64.0, 0.5),
                &EntityType::COW,
            ));
            cow.mob_entity.with_brain(cow.as_ref(), |brain| {
                brain.register_memory(types::HOME.id());
                brain.set(
                    types::HOME,
                    GlobalPos::new(&Dimension::OVERWORLD, BlockPos::new(3, 64, 4)),
                );
            });
            world.entities.store(Arc::new(vec![cow.clone()]));
            if unload {
                world.remove_entities_in_chunks([Vector2::new(0, 0)]).await;
                let chunk = world.level.get_entity_chunk(Vector2::new(0, 0)).await;
                let saved_home = {
                    let records = chunk
                        .data
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    records
                        .first()
                        .and_then(|record| record.get_compound("Brain"))
                        .and_then(|brain| brain.get_compound("memories"))
                        .is_some_and(|memories| memories.get(types::HOME.id().name()).is_some())
                };
                assert!(saved_home);
                assert!(
                    cow.get_entity().removal_reason.load() == Some(RemovalReason::UnloadedToChunk)
                );
                cow.get_entity().remove();
                assert!(
                    cow.get_entity().removal_reason.load() == Some(RemovalReason::UnloadedToChunk)
                );
            } else {
                cow.get_entity().remove();
            }
            let retained_memory = cow.mob_entity.with_brain(cow.as_ref(), |brain| {
                brain.has_memory_value(types::HOME.id())
            });
            assert!(!retained_memory);
            assert!(cow.get_entity().is_removed());
            assert!(world.get_entity_by_id(cow.get_entity().entity_id).is_none());
            world.level.shutdown().await;
        }
        Ok(())
    }
    #[tokio::test]
    async fn removing_a_wither_clears_its_bossbar_registration_without_dropping_loot()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::{
            Entity, EntityBase, ai::test_support::world, boss::wither::WitherEntity,
        };
        use pumpkin_data::entity::EntityType;
        use pumpkin_util::math::vector3::Vector3;
        use std::sync::Arc;
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let wither = WitherEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 0.0),
            &EntityType::WITHER,
        ));
        wither
            .bossbar_players
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(uuid::Uuid::new_v4());
        world.entities.store(Arc::new(vec![wither.clone()]));
        wither.get_entity().remove();
        let empty = wither
            .bossbar_players
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty();
        let no_entities = world.entities.load().is_empty();
        world.level.shutdown().await;
        assert!(empty);
        assert!(no_entities);
        Ok(())
    }

    #[test]
    fn natural_spawn_cap_uses_fixed_eight_chunk_radius() {
        assert_eq!(
            natural_spawn_chunk_count([Vector2::new(0, 0)].into_iter()),
            289
        );
        assert_eq!(
            natural_spawn_chunk_count([Vector2::new(0, 0), Vector2::new(1, 0)].into_iter()),
            306
        );
    }

    #[test]
    fn natural_spawn_chunk_cache_invalidates_when_players_move() {
        let mut cache = NaturalSpawnChunkCache::default();
        assert_eq!(cache.count(vec![Vector2::new(0, 0)]), 289);
        assert_eq!(
            cache.count(vec![Vector2::new(0, 0), Vector2::new(1, 0)]),
            306
        );
        assert_eq!(cache.count(vec![Vector2::new(1, 0)]), 289);
    }

    #[tokio::test]
    async fn passive_cadence_selects_persistent_categories_by_world_age()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::world::natural_spawner::SpawnState;
        use pumpkin_data::entity::MobCategory;

        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        let mut state = SpawnState::empty();
        state.set_spawnable_chunk_count(289);

        world
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .load_from(400, 1);
        let categories = spawn_list_for_tick(&world, &state, true, false);
        assert!(
            !categories
                .iter()
                .any(|category| category.id == MobCategory::CREATURE.id)
        );

        world
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .load_from(1, 400);
        let categories = spawn_list_for_tick(&world, &state, true, false);
        assert!(
            categories
                .iter()
                .any(|category| category.id == MobCategory::CREATURE.id)
        );

        world.level.shutdown().await;
        Ok(())
    }
}
