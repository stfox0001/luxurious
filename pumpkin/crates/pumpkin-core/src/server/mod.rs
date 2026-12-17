use crate::block::registry::BlockRegistry;
use crate::command::commands::default_dispatcher;
use crate::command::commands::defaultgamemode::DefaultGamemode;
use crate::data::VanillaData;
use crate::data::datapack::DatapackManager;
use crate::data::player_server::ServerPlayerData;
use crate::entity::NBTStorage;
use crate::entity::player::simulated_player::SimulatedPlayer;
use crate::item::registry::ItemRegistry;
use crate::net::authentication::fetch_mojang_public_keys;
use crate::net::{ClientPlatform, DisconnectReason, EncryptionError, GameProfile, PlayerConfig};
use crate::plugin::PluginManager;
use crate::plugin::loader::PluginLoader;
use crate::plugin::player::player_login::PlayerLoginEvent;
use crate::plugin::server::server_broadcast::ServerBroadcastEvent;
use crate::server::tick_rate_manager::ServerTickRateManager;
use crate::world::WorldPortal;
use crate::world::custom_bossbar::CustomBossbars;
use crate::world::scoreboard::Scoreboard;
use crate::world::spawn_finder;
use crate::{
    command::node::dispatcher::CommandDispatcher,
    entity::player::Player,
    world::World,
    world::map::{MapData, MapManager},
};
use arc_swap::ArcSwap;
use connection_cache::{CachedBranding, CachedStatus};
use key_store::KeyStore;
use pumpkin_config::{AdvancedConfiguration, BasicConfiguration, chunk::ChunkConfig};
use pumpkin_data::dimension::Dimension;
use pumpkin_data::entity::EntityStatus;
use pumpkin_data::game_rules::GameRule;
use pumpkin_util::permission::PermissionManager;
use pumpkin_util::text::color::NamedColor;
use pumpkin_world::chunk::io::converter::find_outdated_chunks;
use pumpkin_world::generation::generator::{GeneratorInit, VanillaGenerator};
use pumpkin_world::level::Level;
use pumpkin_world::world::WorldPortalExt;
use tracing::{debug, error, info, warn};

use crossbeam::queue::SegQueue;
use pumpkin_protocol::java::client::login::CEncryptionRequest;
use pumpkin_protocol::java::client::play::{CChangeDifficulty, CGameEvent, CTabList, GameEvent};
use pumpkin_protocol::{ClientPacket, java::client::config::CPluginMessage};
use pumpkin_util::Difficulty;
use pumpkin_util::GameMode;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;
use pumpkin_util::world_seed::Seed;
use pumpkin_world::world_info::anvil::{
    AnvilLevelInfo, LEVEL_DAT_BACKUP_FILE_NAME, LEVEL_DAT_FILE_NAME,
};
use pumpkin_world::world_info::data_files::{
    load_saved_data, minecraft_data_dir, update_saved_data,
};
use pumpkin_world::world_info::{
    DataPacks, LevelData, MAXIMUM_SUPPORTED_WORLD_DATA_VERSION, WorldGenSettings, WorldInfoError,
    WorldInfoReader, WorldInfoWriter,
};
use rand::seq::IndexedRandom;
use rayon::prelude::*;
use rsa::PublicKey as RsaPublicKey;
use std::fs;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32};
use std::{future::Future, sync::atomic::Ordering, time::Duration};
use tokio::sync::OnceCell;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

pub mod builtin_test_functions;
mod command_storage;
mod connection_cache;
pub(crate) mod cut_journal;
pub(crate) mod debug_profiler;
pub mod enchantment;
mod key_store;
pub mod perf_profiler;
pub mod recipe;
pub mod regions;
#[cfg(test)]
mod restart_tests;
pub(crate) mod save_cut;
pub mod scheduler;
pub mod seasonal_events;
pub mod server_test_manager;
pub mod structure_editor;
mod test_environment;
pub mod tick_rate_manager;
pub mod tick_stats;
pub mod ticker;

pub use pumpkin_gametest::{GameTestOutcome, GameTestOutcomeStatus, GameTestReporter};
pub use recipe::RecipeManager;
pub use server_test_manager::{GameTestBatchReport, GameTestRetryOptions, GameTestRunRequest};

use crate::data::advancement_data::AdvancementManager;

const SCOREBOARD_FILE: &str = "scoreboard.dat";
const CUSTOM_BOSS_EVENTS_FILE: &str = "custom_boss_events.dat";

/// A portal copy waiting for [`Server::land_portal_arrivals`].
struct PortalArrival {
    /// Source world index, the entity's turn order, then the queueing order.
    key: (usize, u64, u64),
    entity: Arc<dyn crate::entity::EntityBase>,
    transition: crate::world::portal::TeleportTransition,
}

/// Represents a Minecraft server instance.
#[repr(C)]
pub struct Server {
    pub basic_config: BasicConfiguration,
    pub advanced_config: AdvancedConfiguration,

    pub data: VanillaData,

    /// Plugin manager
    pub plugin_manager: Arc<PluginManager>,

    /// Permission manager for the server.
    pub permission_manager: Arc<PermissionManager>,

    /// Handles cryptographic keys for secure communication.
    key_store: OnceCell<Arc<KeyStore>>,
    /// Bedrock OIDC provider keys, fetched on startup for 1.26.10+ token validation.
    pub bedrock_oidc_keys: Arc<OnceCell<(String, pumpkin_auth::jwt::Jwks)>>,
    /// Cached Bedrock server private key (process-lifetime). Generated on first Bedrock login and reused.
    /// Manages server status information.
    listing: std::sync::Mutex<CachedStatus>,
    /// Saves server branding information.
    branding: CachedBranding,
    /// Saves and dispatches commands to appropriate handlers.
    pub command_dispatcher: ArcSwap<CommandDispatcher>,
    /// Block behaviour.
    pub block_registry: Arc<BlockRegistry>,
    /// Item behaviour.
    pub item_registry: Arc<ItemRegistry>,
    /// Manages multiple worlds within the server.
    pub worlds: ArcSwap<Vec<Arc<World>>>,
    /// All the dimensions that exist on the server.
    pub dimensions: Vec<Dimension>,
    /// Assigns unique IDs to containers.
    container_id: AtomicU32,
    pub recipe_manager: Arc<recipe::RecipeManager>,
    pub datapack_manager: Arc<crate::data::datapack::DatapackManager>,
    game_test_state: server_test_manager::GameTestServerState,
    game_test_driver: server_test_manager::GameTestDriver,
    pub enchantment_manager: Arc<enchantment::EnchantmentManager>,
    /// Assigns unique IDs to maps.
    map_id: AtomicI32,
    /// Mojang's public keys, used for chat session signing
    /// Pulled from Mojang API on startup
    pub mojang_public_keys: ArcSwap<Vec<RsaPublicKey>>,
    /// The server's custom bossbars
    pub bossbars: pumpkin_inventory::packet_lock::PacketMutex<CustomBossbars>,
    /// The scoreboard of the whole server. Every world holds this one.
    pub scoreboard: Arc<pumpkin_inventory::packet_lock::PacketMutex<Scoreboard>>,
    /// The admitted players, whichever world holds them. A player that changes worlds is in
    /// neither world's list for a moment, and scoreboard packets must still reach it, as
    /// vanilla sends them to every player of its `PlayerList`.
    pub(crate) players: ArcSwap<Vec<Arc<Player>>>,
    /// Manages all maps on the server
    pub map_manager: MapManager,
    /// The default gamemode when a player joins the server (reset every restart)
    pub defaultgamemode: std::sync::Mutex<DefaultGamemode>,
    /// Manages player data storage
    pub player_data_storage: ServerPlayerData,
    /// Command storage for `/data` command
    pub command_storage:
        std::sync::Mutex<std::collections::HashMap<String, pumpkin_nbt::compound::NbtCompound>>,
    /// Global server stopwatches
    pub stopwatches: std::sync::Mutex<crate::world::stopwatches::Stopwatches>,
    /// Global server random sequences
    pub random_sequences: std::sync::Mutex<crate::world::random_sequences::RandomSequences>,
    // Manages player advancement
    pub advancement_manager: Arc<AdvancementManager>,
    // Whether the server whitelist is on or off
    pub white_list: AtomicBool,
    /// Manages the server's tick rate, freezing, and sprinting
    pub tick_rate_manager: Arc<ServerTickRateManager>,
    /// Durations of the last 100 ticks, for performance analysis
    pub tick_stats: tick_stats::TickStats,
    /// Total number of ticks processed by the server
    pub tick_count: AtomicI32,
    /// Owns the server-wide tick profiling session used by `/debug`.
    pub(crate) debug_profiler: debug_profiler::DebugProfiler,
    /// The metrics recording session driven by `/perf`
    pub perf_profiler: perf_profiler::PerfProfiler,
    /// Random unique Server ID used by Bedrock Edition
    pub server_guid: u64,
    /// Player idle timeout in minutes (0 = disabled)
    pub player_idle_timeout: AtomicI32,
    /// Manages scheduled tasks (e.g. from plugins)
    /// Manages scheduled datapack functions (`/schedule`)
    tasks: TaskTracker,
    pub runtime: tokio::runtime::Handle,
    /// Dedicated Rayon thread pool for synchronous world and entity simulation (ticks).
    pub simulation_pool: Arc<rayon::ThreadPool>,
    /// Dedicated Rayon thread pool for background CPU computation (RSA, Bedrock crypto, compression).
    pub compute_pool: Arc<rayon::ThreadPool>,
    pub management_hub: Arc<crate::net::management::hub::ManagementHub>,
    /// Cancelled when this server should stop. A child of [`crate::STOP_INTERRUPT`], so a
    /// process-wide stop reaches it, while an integrated server can stop without ending the
    /// process.
    pub stop_token: CancellationToken,
    /// Set once shutdown closes admission, so the shutdown kick pass sees every admitted player.
    admission_closed: std::sync::RwLock<bool>,
    /// The newer Luxurious version the startup update check found, if any.
    pub available_update: std::sync::OnceLock<crate::update_checker::UpdateInfo>,

    // world stuff which maybe should be put into a struct
    pub level_info: Arc<ArcSwap<LevelData>>,
    world_info_writer: Arc<dyn WorldInfoWriter>,
    /// Held while [`Self::save_world_info`] writes.
    world_info_save: std::sync::Mutex<()>,
    /// The autosave cuts of region mode (S12).
    pub(crate) save_cut_state: save_cut::SaveCutState,
    /// What the next tick runs, e.g. the commands of the console.
    tick_tasks: SegQueue<TickTask>,
    /// vpsand: portal copies (falling blocks) that enter their world right after the world
    /// that sent them ticked (`global`, lockstep regions).
    portal_arrivals: std::sync::Mutex<Vec<PortalArrival>>,
    portal_arrival_seq: std::sync::atomic::AtomicU64,
    /// The region loops (S9): set in `regions` mode, empty in `global`.
    region_loops: std::sync::OnceLock<Arc<regions::scheduler::RegionLoops>>,
}

/// Older data has no converter here, so it must not be taken for current data.
fn check_world_version(
    world_path: &std::path::Path,
    level_info: LevelData,
    allow_outdated: bool,
    chunk_format: &ChunkConfig,
) -> Result<LevelData, WorldInfoError> {
    /// Region files named in the log.
    const MAX_LISTED: usize = 20;

    if allow_outdated {
        return Ok(level_info);
    }
    if level_info.data_version != MAXIMUM_SUPPORTED_WORLD_DATA_VERSION {
        return Err(WorldInfoError::UnsupportedDataVersion(
            level_info.data_version,
        ));
    }
    let outdated = find_outdated_chunks(world_path, chunk_format);
    if let Some(first) = outdated.first() {
        error!("The world has chunks of another game version, nothing in it was changed:");
        for region in outdated.iter().take(MAX_LISTED) {
            error!("  {region}");
        }
        if outdated.len() > MAX_LISTED {
            error!("  and {} more files", outdated.len() - MAX_LISTED);
        }
        return Err(WorldInfoError::UnsupportedDataVersion(first.version));
    }
    Ok(level_info)
}

type TickTask = Box<dyn FnOnce(&Arc<Server>) + Send>;

/// The data of a new world that a plugin makes.
fn new_level_data(
    server: &LevelData,
    settings: WorldGenSettings,
    dimension: &Dimension,
) -> LevelData {
    let seed = Seed(settings.seed as u64);
    let is_flat = settings
        .dimensions
        .get(dimension.minecraft_name)
        .is_some_and(|definition| definition.generator.generator_type == "minecraft:flat");
    let mut info = if is_flat {
        LevelData::default(seed)
    } else {
        LevelData::from_world_generator(seed, &VanillaGenerator::new(seed, dimension.clone()))
    };
    info.world_gen_settings = settings;
    info.difficulty = server.difficulty;
    info.data_packs = server.data_packs.clone();
    info.enabled_features.clone_from(&server.enabled_features);
    info
}

impl Server {
    #[expect(clippy::too_many_lines)]
    pub async fn new(
        basic_config: BasicConfiguration,
        advanced_config: AdvancedConfiguration,
        vanilla_data: VanillaData,
        plugin_loaders: Vec<Arc<dyn PluginLoader>>,
    ) -> Result<Arc<Self>, WorldInfoError> {
        // Preserve the legacy off-only switches; apply either setting for these opt-ins.
        for (name, on) in advanced_config.optimizations.switches() {
            if matches!(
                name,
                "cramming_short_count" | "cramming_owned_event" | "dense_villager_push"
            ) {
                if pumpkin_util::lith::set(name, on) && on {
                    info!("Opt-in optimisation {name} is on");
                }
            } else if !on && pumpkin_util::lith::set(name, false) {
                info!("Optimisation {name} is off");
            }
        }
        let permission_manager = Arc::new(PermissionManager::new());
        // First register the default commands. After that, plugins can put in their own.
        let command_dispatcher = ArcSwap::from_pointee(default_dispatcher(
            &permission_manager,
            &advanced_config.commands,
        ));

        crate::command::set_broadcast_console_to_ops(
            advanced_config.commands.broadcast_console_to_ops,
        );

        let world_path = basic_config.get_world_path();

        let block_registry = super::block::registry::default_registry();

        let allow_outdated = advanced_config.world.allow_outdated_chunks;
        let level_info = match AnvilLevelInfo
            .read_world_info(&world_path)
            .and_then(|level_info| {
                check_world_version(
                    &world_path,
                    level_info,
                    allow_outdated,
                    &advanced_config.world.chunk,
                )
            }) {
            Ok(mut level_info) => {
                DatapackManager::configure_world_packs(&world_path, &mut level_info, false);
                let dat_path = world_path.join(LEVEL_DAT_FILE_NAME);
                if dat_path.exists() {
                    let backup_path = world_path.join(LEVEL_DAT_BACKUP_FILE_NAME);
                    if let Err(err) = fs::copy(&dat_path, &backup_path) {
                        warn!("Failed to create backup {LEVEL_DAT_BACKUP_FILE_NAME}: {err}");
                    }
                }
                level_info
            }
            Err(WorldInfoError::InfoNotFound) => {
                warn!(
                    "No {LEVEL_DAT_FILE_NAME} in {}, creating a new world with seed {}",
                    world_path.display(),
                    basic_config.seed.0 as i64
                );
                let overworld_gen = pumpkin_world::generation::generator::VanillaGenerator::new(
                    basic_config.seed,
                    Dimension::OVERWORLD,
                );
                let mut default_data =
                    LevelData::from_world_generator(basic_config.seed, &overworld_gen);
                if basic_config.hardcore {
                    default_data.difficulty = Difficulty::Hard;
                    default_data.difficulty_locked = true;
                }
                default_data.data_packs = DataPacks {
                    enabled: basic_config.initial_enabled_packs.clone(),
                    disabled: basic_config.initial_disabled_packs.clone(),
                };
                DatapackManager::configure_world_packs(&world_path, &mut default_data, true);
                AnvilLevelInfo.write_world_info(&default_data, &world_path)?;
                default_data
            }
            Err(
                error @ (WorldInfoError::UnsupportedDataVersion(_)
                | WorldInfoError::UnsupportedLevelVersion(_)),
            ) => {
                error!("Failed to load world info!");
                error!("{error}");
                error!(
                    "Nothing was changed. Convert a copy of the world to Minecraft 26.3 first, with \"Optimize World\" in the game or --forceUpgrade of the original server."
                );
                return Err(error);
            }
            Err(error) => {
                error!("Failed to load the world data in {}!", world_path.display());
                error!("{error}");
                error!(
                    "Refusing to continue: a default world would generate different terrain on top of the existing region files. Restore {LEVEL_DAT_FILE_NAME} from {LEVEL_DAT_BACKUP_FILE_NAME}, which also holds a copy of the world seed, or move the world folder aside to start a new world."
                );
                error!("Failed to load the world data! See the logs for more info.");
                return Err(error);
            }
        };

        let mut level_info = level_info;
        if basic_config.hardcore {
            level_info.difficulty = Difficulty::Hard;
            level_info.difficulty_locked = true;
            if let Err(err) = AnvilLevelInfo.write_world_info(&level_info, &world_path) {
                error!("Failed to persist hardcore difficulty fix: {err}");
            }
        }

        let seed = level_info.world_gen_settings.seed;
        let level_info = Arc::new(ArcSwap::new(Arc::new(level_info)));

        let listing = std::sync::Mutex::new(CachedStatus::new(
            &basic_config,
            &advanced_config.networking.java.motd,
            advanced_config.networking.java.max_players,
        ));
        let defaultgamemode = std::sync::Mutex::new(DefaultGamemode {
            gamemode: basic_config.default_gamemode,
        });
        let players_dir = world_path.join("players");
        let player_data_storage = ServerPlayerData::new(
            players_dir.join("data"),
            Duration::from_secs(advanced_config.player_data.save_player_cron_interval),
            advanced_config.player_data.save_player_data,
        );
        // s12t: a save cut that was being written when the server was killed is written again
        // (`cut_journal`), before any world is opened and any player is read. If that fails the
        // server does not start: the journal is the only record of that cut, and a later save
        // would replace it.
        if let Err(error) =
            cut_journal::recover(&world_path, &advanced_config.world, |uuid, data| {
                player_data_storage
                    .replay_player_data(uuid, data)
                    .map_err(|error| error.to_string())
            })
            .await
        {
            error!("{error}");
            error!(
                "Refusing to start: fix the cause (disk space, file permissions, a file held by \
                 another program) and start again; or move {} out of {} to start without that \
                 save (what moved between the player files and the entity files in it may then \
                 be doubled or lost).",
                cut_journal::FILE_NAME,
                world_path.display()
            );
            return Err(WorldInfoError::IoError(std::io::Error::other(error)));
        }
        let advancement_manager = Arc::new(AdvancementManager::new(
            players_dir.clone(),
            advanced_config.advancement.enabled,
            advanced_config.advancement.save_advancements,
        ));
        let white_list = AtomicBool::new(basic_config.white_list);

        let tick_rate_manager = Arc::new(ServerTickRateManager::new(basic_config.tps));

        let dimensions = {
            let mut dimensions = vec![Dimension::OVERWORLD];
            if basic_config.allow_nether {
                dimensions.push(Dimension::THE_NETHER);
            }
            if basic_config.allow_end {
                dimensions.push(Dimension::THE_END);
            }
            dimensions
        };
        info!(
            "Enabled dimensions: {:?}",
            dimensions
                .iter()
                .map(|d| d.minecraft_name)
                .collect::<Vec<_>>()
        );

        let management_settings = Arc::new(crate::net::management::hub::ManagementSettings::new(
            &basic_config,
            &advanced_config,
            &advanced_config.networking.management,
        ));
        let management_hub = Arc::new(crate::net::management::hub::ManagementHub::new(
            management_settings,
        ));

        let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        let simulation_pool = Arc::new(
            rayon::ThreadPoolBuilder::new()
                .num_threads(cpus)
                .thread_name(|i| format!("Simulation-{i}"))
                .stack_size(crate::plugin::NATIVE_PLUGIN_STACK_SIZE)
                .start_handler(|_| {
                    crate::plugin::run_native_plugins_on_this_thread();
                    crate::block::entities::output_signal::drain_marks_on_this_thread();
                })
                .build()
                .map_err(|e| WorldInfoError::IoError(std::io::Error::other(e)))?,
        );
        let compute_threads = (cpus / 2).clamp(2, 8);
        let compute_pool = Arc::new(
            rayon::ThreadPoolBuilder::new()
                .num_threads(compute_threads)
                .thread_name(|i| format!("Compute-{i}"))
                .build()
                .map_err(|e| WorldInfoError::IoError(std::io::Error::other(e)))?,
        );

        let data_dir = minecraft_data_dir(&world_path);
        let scoreboard = Scoreboard::from_nbt(&load_saved_data(&data_dir.join(SCOREBOARD_FILE))?);
        let bossbars =
            CustomBossbars::from_nbt(&load_saved_data(&data_dir.join(CUSTOM_BOSS_EVENTS_FILE))?);
        let command_storage = command_storage::load(&world_path)?;
        let map_manager = MapManager::new(&world_path);
        // Older Pumpkin versions only had the id in level.dat.
        let next_map_id = map_manager.load_next_id()?.max(level_info.load().map_id);

        let server = Self {
            basic_config,
            advanced_config,
            data: vanilla_data,
            plugin_manager: Arc::new(PluginManager::new(plugin_loaders)),
            permission_manager,
            container_id: 0.into(),
            recipe_manager: Arc::new(recipe::RecipeManager::new()),
            datapack_manager: Arc::new(crate::data::datapack::DatapackManager::new()),
            game_test_state: server_test_manager::GameTestServerState::default(),
            game_test_driver: server_test_manager::GameTestDriver::default(),
            enchantment_manager: Arc::new(enchantment::EnchantmentManager::new()),
            map_id: next_map_id.into(),
            worlds: ArcSwap::from_pointee(vec![]),
            dimensions,
            command_dispatcher,
            block_registry: block_registry.clone(),
            item_registry: super::item::items::default_registry(),
            key_store: OnceCell::new(),
            bedrock_oidc_keys: Arc::new(OnceCell::new()),
            listing,
            branding: CachedBranding::new(),
            bossbars: pumpkin_inventory::packet_lock::PacketMutex::new(bossbars),
            scoreboard: Arc::new(pumpkin_inventory::packet_lock::PacketMutex::new(scoreboard)),
            players: ArcSwap::default(),
            map_manager,
            defaultgamemode,
            player_data_storage,
            command_storage: std::sync::Mutex::new(command_storage),
            stopwatches: std::sync::Mutex::new(crate::world::stopwatches::Stopwatches::new()),
            random_sequences: std::sync::Mutex::new(
                crate::world::random_sequences::RandomSequences::new(),
            ),
            advancement_manager,
            white_list,
            tick_rate_manager,
            tick_stats: tick_stats::TickStats::new(),
            tick_count: AtomicI32::new(0),
            debug_profiler: debug_profiler::DebugProfiler::new(),
            perf_profiler: perf_profiler::PerfProfiler::default(),
            tasks: TaskTracker::new(),
            stop_token: crate::STOP_INTERRUPT.child_token(),
            admission_closed: std::sync::RwLock::new(false),
            runtime: tokio::runtime::Handle::current(),
            simulation_pool,
            compute_pool,
            server_guid: rand::random(),
            player_idle_timeout: AtomicI32::new(0),
            mojang_public_keys: ArcSwap::from_pointee(Vec::new()),
            world_info_writer: Arc::new(AnvilLevelInfo),
            world_info_save: std::sync::Mutex::default(),
            save_cut_state: save_cut::SaveCutState::default(),
            tick_tasks: SegQueue::new(),
            portal_arrivals: std::sync::Mutex::new(Vec::new()),
            portal_arrival_seq: std::sync::atomic::AtomicU64::new(0),
            region_loops: std::sync::OnceLock::new(),
            level_info,
            management_hub,
            available_update: std::sync::OnceLock::new(),
        };
        let server = Arc::new(server);
        server.install_region_loops();

        // Fetch / generate keys in background tasks to avoid blocking startup
        let server_clone = server.clone();
        server.spawn_task(async move {
            let key_store = Arc::new(KeyStore::new());
            let _ = server_clone.key_store.set(key_store);
        });

        if server.basic_config.allow_chat_reports {
            let server_clone = server.clone();
            server.spawn_task(async move {
                let auth_config = server_clone
                    .advanced_config
                    .networking
                    .java
                    .authentication
                    .clone();
                let keys = fetch_mojang_public_keys(&auth_config)
                    .await
                    .unwrap_or_else(|e| {
                        error!("Failed to fetch Mojang keys: {e}");
                        Vec::new()
                    });
                server_clone.mojang_public_keys.store(Arc::new(keys));
            });
        }

        if server.advanced_config.networking.bedrock.online_mode
            && server
                .advanced_config
                .networking
                .bedrock
                .authentication
                .enabled
        {
            let server_clone = server.clone();
            server.spawn_task(async move {
                let auth = server_clone
                    .advanced_config
                    .networking
                    .bedrock
                    .authentication
                    .clone();
                let keys = match pumpkin_auth::jwt::fetch_oidc_jwks(
                    auth.url.as_deref(),
                    auth.connect_timeout,
                    auth.read_timeout,
                )
                .await
                {
                    Ok(keys) => keys,
                    Err(error) => {
                        error!("Failed to fetch Bedrock OIDC keys: {error}");
                        (String::new(), pumpkin_auth::jwt::Jwks { keys: Vec::new() })
                    }
                };
                let _ = server_clone.bedrock_oidc_keys.set(keys);
            });
        }

        let level_data = server.level_info.load_full();
        let mut dimension_definitions = std::collections::HashMap::new();
        server.datapack_manager.load_all_with_dimensions(
            &world_path,
            &level_data.data_packs.enabled,
            &server.recipe_manager,
            Some(&mut dimension_definitions),
        );
        let dimensions = DatapackManager::resolve_dimensions(
            level_data.world_gen_settings.dimensions.clone(),
            dimension_definitions,
            &server.dimensions,
        )?;

        let mut worlds_vec = Vec::new();
        for dim in &server.dimensions {
            info!(
                "Loading {}",
                TextComponent::text(dim.minecraft_name.to_string())
                    .color_named(NamedColor::DarkGreen)
                    .to_pretty_console()
            );
            let config = Arc::new(server.advanced_config.world.clone());
            let dim = server
                .datapack_manager
                .with_dimension_type_attributes(dim.clone());
            let generator = dimensions
                .get(dim.minecraft_name)
                .map(|definition| &definition.generator);
            let level = Level::from_root_folder_with_generator(
                &config,
                world_path.clone(),
                seed,
                dim.clone(),
                generator,
                level_data.world_gen_settings.generate_structures,
            );
            let world = Arc::new(World::load(
                level.clone(),
                server.level_info.clone(),
                dim,
                block_registry.clone(),
                Arc::downgrade(&server),
            ));
            let portal: Arc<dyn WorldPortalExt> = Arc::new(WorldPortal(world.clone()));
            level.world_portal.store(Arc::new(Some(portal)));
            world.load_environment(&level_data);
            level.light_engine.start_thread(&level);
            // `[world.regions] mode = "regions"`: the world ticks in region scope (S7).
            world.enable_regions_from_config(&server.advanced_config.world.regions);
            worlds_vec.push(world);
        }

        // TODO: Refactor startup to share the resolved Overworld generator with these callbacks
        // while keeping world publication after them. Until then, Nether and End callbacks can
        // see the saved generator's flatness when a datapack overrides the Overworld.
        for world in &worlds_vec {
            let mut world_init_event =
                crate::plugin::api::events::world::world_init::WorldInitEvent::new(world.clone());
            world_init_event = server.plugin_manager.fire(&server, world_init_event).await;

            let mut world_load_event =
                crate::plugin::api::events::world::world_load::WorldLoadEvent::new(world.clone());
            world_load_event = server.plugin_manager.fire(&server, world_load_event).await;
        }

        server.worlds.store(Arc::new(worlds_vec));

        // Vanilla `setInitialSpawn` runs only while the world is being created. The other
        // dimensions get their own spawn then too, as Paper's `world_nether` / `world_the_end`
        // do (their climate has no spawn target, so the search starts at chunk 0, 0). Worlds
        // that exist already keep using the server spawn there, and no chunk is loaded.
        if level_data
            .needs_initial_spawn(|| VanillaGenerator::new(Seed(seed as u64), Dimension::OVERWORLD))
        {
            let origin = Vector2::new(level_data.spawn_x >> 4, level_data.spawn_z >> 4);
            let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
            spawn_finder::set_initial_spawn(&world, origin).await;
            for dimension in &server.dimensions {
                let name = dimension.minecraft_name;
                if *dimension != Dimension::OVERWORLD
                    && !level_data.dimension_spawns.contains_key(name)
                {
                    let world = server.get_world_from_dimension(dimension);
                    spawn_finder::set_initial_spawn(&world, Vector2::new(0, 0)).await;
                }
            }
        }

        info!("All worlds loaded successfully.");

        Ok(server)
    }

    /// Spawns a task associated with this server. All tasks spawned with this method are awaited
    /// when the server stops. This means tasks should complete in a reasonable (no looping) amount of time.
    pub fn spawn_task<F>(&self, task: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.tasks.spawn_on(task, &self.runtime)
    }

    pub fn get_world_from_dimension(&self, dimension: &Dimension) -> Arc<World> {
        let worlds = self.worlds.load();
        worlds
            .iter()
            .find(|w| w.dimension.minecraft_name == dimension.minecraft_name)
            .cloned()
            .or_else(|| worlds.first().cloned())
            .unwrap_or_else(|| {
                error!("No default world exists");
                std::process::exit(1);
            })
    }

    /// The world of the world spawn, where players without a spawn point start.
    pub fn spawn_world(&self) -> Arc<World> {
        let dimension = self.level_info.load().spawn_dimension.clone();
        self.worlds
            .load()
            .iter()
            .find(|world| world.dimension.minecraft_name == dimension)
            .cloned()
            .unwrap_or_else(|| self.get_world_from_dimension(&Dimension::OVERWORLD))
    }

    /// Opens a world beside the one of the server. Without an own `level.dat` it continues with
    /// a copy of the server's data and the same seed.
    pub fn create_world(self: &Arc<Self>, name: String, dimension: Dimension) -> Arc<World> {
        self.create_world_with(name, dimension, None)
    }

    /// Like [`Self::create_world`], but a world that does not exist yet gets `settings`, the
    /// default game rules and a spawn of its own.
    pub fn create_world_with(
        self: &Arc<Self>,
        name: String,
        dimension: Dimension,
        settings: Option<WorldGenSettings>,
    ) -> Arc<World> {
        {
            let worlds = self.worlds.load();
            let world = worlds
                .iter()
                .find(|w| w.get_world_name() == name && w.dimension == dimension)
                .cloned();
            if let Some(world) = world {
                return world;
            }
        }

        let world_path = self.basic_config.get_world_path().join(name);
        let registry = self.block_registry.clone();
        let is_new = !world_path.exists();
        let mut needs_spawn = false;
        let level_info = match AnvilLevelInfo.read_world_info(&world_path) {
            Ok(info) => Arc::new(ArcSwap::from_pointee(info)),
            Err(WorldInfoError::InfoNotFound) => {
                let server_info = self.level_info.load();
                let info = match settings {
                    Some(settings) if is_new => {
                        needs_spawn = true;
                        new_level_data(&server_info, settings, &dimension)
                    }
                    _ => LevelData::clone(&server_info),
                };
                Arc::new(ArcSwap::from_pointee(info))
            }
            Err(error) => {
                error!(
                    "Failed to read {}: {error}",
                    world_path.join("level.dat").display()
                );
                self.level_info.clone()
            }
        };
        let weak = Arc::downgrade(self);
        let config = Arc::new(self.advanced_config.world.clone());

        let dimension = self
            .datapack_manager
            .with_dimension_type_attributes(dimension);
        let info = level_info.load_full();
        let generation = &info.world_gen_settings;
        let generator = generation
            .dimensions
            .get(dimension.minecraft_name)
            .map(|definition| &definition.generator);
        let level = Level::from_root_folder_with_generator(
            &config,
            world_path,
            generation.seed,
            dimension.clone(),
            generator,
            generation.generate_structures,
        );
        let world: World = World::load(level.clone(), level_info, dimension, registry, weak);
        let world = Arc::new(world);
        world.load_environment(&info);
        level.light_engine.start_thread(&level);
        // `[world.regions] mode = "regions"`: the world ticks in region scope (S7).
        world.enable_regions_from_config(&self.advanced_config.world.regions);
        let portal: Arc<dyn WorldPortalExt> = Arc::new(WorldPortal(world.clone()));
        level.world_portal.store(Arc::new(Some(portal)));
        self.worlds.rcu(|worlds| {
            let mut new_worlds = (**worlds).clone();
            new_worlds.push(world.clone());
            new_worlds
        });
        let event =
            crate::plugin::api::events::world::world_init::WorldInitEvent::new(world.clone());
        self.plugin_manager.fire_blocking(self, event);
        if needs_spawn {
            let origin = Vector2::new(info.spawn_x >> 4, info.spawn_z >> 4);
            PluginManager::block_on(self, spawn_finder::set_initial_spawn(&world, origin));
            self.save_own_level_info(&world);
        }
        world
    }

    /// Writes the `level.dat` of a world that does not share the one of the server.
    fn save_own_level_info(&self, world: &World) {
        if Arc::ptr_eq(&world.level_info, &self.level_info) {
            return;
        }
        let mut info = LevelData::clone(&world.level_info.load());
        world.write_environment(&mut info);
        let folder = &world.level.level_folder.root_folder;
        if let Err(error) = self.world_info_writer.write_world_info(&info, folder) {
            error!(
                "Failed to save the level.dat in {}: {error}",
                folder.display()
            );
        }
    }

    pub async fn unload_world(&self, name: &str) -> Result<(), String> {
        let worlds = self.worlds.load();
        let world_to_unload = Self::find_world_by_name(&worlds, name)
            .cloned()
            .ok_or_else(|| format!("World '{name}' not found"))?;

        if let Some(first_world) = worlds.first()
            && Arc::ptr_eq(first_world, &world_to_unload)
        {
            return Err("Cannot unload the primary/default world".to_string());
        }

        let player_count = world_to_unload.players.load().len();
        if player_count > 0 {
            return Err(format!(
                "Cannot unload world '{name}': {player_count} players are still in this world"
            ));
        }

        if let Some(server) = world_to_unload.server.upgrade()
            && server.saves_take_cut()
            && world_to_unload.regions().is_some()
        {
            self.unload_region_world(&server, &world_to_unload, name)
                .await;
            return Ok(());
        }
        // sandfix: portal copies handed to it between free region loops enter it before it is
        // saved (a core root each), instead of being dropped.
        if let Some(server) = world_to_unload.server.upgrade() {
            for copy in crate::entity::region_portal::take_world(world_to_unload.instance_id) {
                crate::entity::arrive_through_portal_async_pub(
                    &server,
                    copy.entity,
                    copy.transition,
                )
                .await;
            }
        }
        world_to_unload.shutdown().await;
        self.save_own_level_info(&world_to_unload);
        world_to_unload.unload().await;

        self.worlds.rcu(|w_list| {
            let mut new_list = (**w_list).clone();
            new_list.retain(|w| !Arc::ptr_eq(w, &world_to_unload));
            new_list
        });
        if world_to_unload.regions().is_some() {
            // Regions without the save cut (no core roots): the loops forget the world's
            // regions after the save, then its queued region tasks are dropped.
            if let Some(loops) = self.region_loops() {
                let loops = loops.clone();
                let world = world_to_unload.clone();
                let _ = self
                    .runtime
                    .spawn_blocking(move || loops.forget_world(&world, &[]))
                    .await;
            }
            regions::tasks::forget_world(world_to_unload.instance_id);
            regions::plugin_tasks::forget_world(world_to_unload.instance_id);
        }

        Ok(())
    }

    /// [`Self::unload_world`] in region mode (S12). The world's ticks stop before it is saved
    /// (S12 fix): it leaves the list (no teleport or portal finds it), the loops forget its
    /// regions (a tick still running ends first, unless its region is lent to the calling chain,
    /// which that tick would wait for) and its queued region tasks are dropped. Then one cut
    /// serializes its entities and retires them (a late portal or teleport task can no longer
    /// move one out, which would save it twice), and the world is shut down and unloaded.
    async fn unload_region_world(&self, server: &Arc<Self>, world: &Arc<World>, name: &str) {
        self.worlds.rcu(|w_list| {
            let mut new_list = (**w_list).clone();
            new_list.retain(|w| !Arc::ptr_eq(w, world));
            new_list
        });
        if let Some(loops) = self.region_loops() {
            // Regions the caller's chain borrowed (a plugin's unload): their tick, if one is
            // running, waits for this chain, so it is not waited for.
            let lent: Vec<_> = regions::borrow::current_chain()
                .map(|chain| {
                    let token = regions::borrow::main_token();
                    world
                        .regions()
                        .map(|regions| regions.regions())
                        .unwrap_or_default()
                        .iter()
                        .filter(|region| token.holds(chain, region.id))
                        .map(|region| region.id)
                        .collect()
                })
                .unwrap_or_default();
            let (loops, forgotten) = (loops.clone(), world.clone());
            let _ = self
                .runtime
                .spawn_blocking(move || loops.forget_world(&forgotten, &lent))
                .await;
        }
        // sandfix: portal copies handed to it enter it now (its ticks stopped), so the cut
        // below saves them, instead of being dropped with its region tasks.
        for copy in crate::entity::region_portal::take_world(world.instance_id) {
            crate::entity::arrive_through_portal_now(&copy.entity, copy.transition);
        }
        regions::tasks::forget_world(world.instance_id);
        regions::plugin_tasks::forget_world(world.instance_id);

        let cut_world = world.clone();
        match server
            .save_cut(vec![world.clone()], move |cut| {
                let skip = |chunk| cut.skips_chunk(&cut_world, chunk);
                let entities = cut_world.shutdown_entities(&skip);
                cut_world.retire_entities(&skip);
                entities
            })
            .await
        {
            Ok(entities) => world.shutdown_with(Some(entities)).await,
            Err(err) => {
                error!("The save cut of world '{name}' failed ({err}); saving without it");
                world.shutdown().await;
            }
        }
        self.save_own_level_info(world);
        world.unload().await;
    }

    /// Writes `level.dat` and the data files that belong to the whole server. This waits for
    /// the disk; see [`Self::save_world_info_async`].
    ///
    /// # Errors
    /// Returns the first error. The files after it are still written.
    pub fn save_world_info(&self) -> Result<(), WorldInfoError> {
        // Without this, a save that began earlier could overwrite this one.
        let _guard = self
            .world_info_save
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut level_data = LevelData::clone(&self.level_info.load());
        // Worlds that plugins made can have the same dimension, but they come later.
        let worlds = self.worlds.load();
        for dimension in &self.dimensions {
            let name = dimension.minecraft_name;
            if let Some(world) = worlds.iter().find(|w| w.dimension.minecraft_name == name) {
                world.write_environment(&mut level_data);
            }
        }
        for world in worlds.iter() {
            self.save_own_level_info(world);
        }

        let world_path = self.basic_config.get_world_path();
        let data_dir = minecraft_data_dir(&world_path);
        let version = MAXIMUM_SUPPORTED_WORLD_DATA_VERSION;
        let level_result = self
            .world_info_writer
            .write_world_info(&level_data, &world_path);
        // A copy, because a large scoreboard takes a while to write and the tick needs the lock.
        let scoreboard = self
            .scoreboard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let scoreboard_result =
            update_saved_data(&data_dir.join(SCOREBOARD_FILE), version, |data| {
                scoreboard.write_nbt(data);
            });
        let bossbars_result =
            update_saved_data(&data_dir.join(CUSTOM_BOSS_EVENTS_FILE), version, |data| {
                self.bossbars
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .write_nbt(data);
            });
        let storage_result = command_storage::save(&world_path, &self.command_storage);
        let maps_result = self.map_manager.save(self.map_id.load(Ordering::SeqCst));
        level_result
            .and(scoreboard_result)
            .and(bossbars_result)
            .and(storage_result)
            .and(maps_result)
    }

    /// [`Self::save_world_info`] on a thread that may wait for the disk.
    async fn save_world_info_async(self: &Arc<Self>) -> Result<(), WorldInfoError> {
        let server = self.clone();
        self.runtime
            .spawn_blocking(move || server.save_world_info())
            .await
            .map_err(|error| WorldInfoError::IoError(std::io::Error::other(error)))?
    }

    /// Saves the entities and data files of `world`, and the files of the server with its first
    /// world. The chunk system saves the chunks.
    pub(crate) fn autosave_world_data(self: &Arc<Self>, world: Arc<World>) {
        let server = self.clone();
        // Region mode (S12): the ticket is taken now, so the worlds due on this tick share one
        // cut.
        let cut_ticket = self.saves_take_cut().then(|| self.request_autosave_cut());
        self.spawn_task(async move {
            world.save_worldborder().await;
            world.save_scheduled_functions().await;
            world.save_dragon_fight().await;
            world.save_world_plugin_data().await;
            if let Some(ticket) = cut_ticket {
                // Region mode (S12): the entities of every world in one cut.
                server.autosave_entities_cut(ticket).await;
            } else {
                world.save_entities().await;
            }
            let is_first = |first: &Arc<World>| Arc::ptr_eq(first, &world);
            if server.worlds.load().first().is_some_and(is_first)
                && let Err(error) = server.save_world_info_async().await
            {
                error!("Failed to save world info: {error}");
            }
        });
    }

    pub fn reload_datapacks(&self) {
        let enabled_packs = self.level_info.load().data_packs.enabled.clone();
        let world_path = self.basic_config.get_world_path();
        self.datapack_manager
            .load_all(&world_path, &enabled_packs, &self.recipe_manager);

        for player in self.get_all_players() {
            player.send_recipe_book(self);
        }
    }

    #[must_use]
    pub fn get_known_packs<'a>(
        &self,
        server_version: &'a str,
        loaded_packs: &'a [crate::data::datapack::LoadedDatapack],
    ) -> Vec<pumpkin_protocol::KnownPack<'a>> {
        self.datapack_manager
            .get_known_packs(self, server_version, loaded_packs)
    }

    #[must_use]
    pub fn get_enabled_features(&self) -> Vec<&'static str> {
        DatapackManager::get_enabled_features(self)
    }

    #[must_use]
    pub fn is_feature_enabled(&self, feature: &str) -> bool {
        DatapackManager::is_feature_enabled(self, feature)
    }

    pub async fn save_all(self: &Arc<Self>) -> Result<(), String> {
        if self.saves_take_cut() {
            // Region mode (S12, FINAL §3.12): one consistent cut over every world.
            return self.save_all_cut().await;
        }
        self.management_hub.broadcast_server_saving();

        // One file that cannot be written must not keep the chunks from being saved.
        let world_info_result = self.save_world_info_async().await.map_err(|err| {
            error!("Failed to save world info: {err}");
            format!("Failed to save world info: {err}")
        });

        if let Err(err) = self.player_data_storage.save_all_players(self) {
            error!("Failed to save player data: {err}");
            return Err(format!("Failed to save player data: {err}"));
        }

        if let Err(err) = self
            .advancement_manager
            .save_all_players(&self.get_all_players())
        {
            error!("Failed to save player advancements: {err}");
            return Err(format!("Failed to save player advancements: {err}"));
        }

        for world in self.worlds.load().iter() {
            world.save().await;
        }

        world_info_result?;
        self.management_hub.broadcast_server_saved();

        Ok(())
    }

    /// Adds a new player to the server.
    ///
    /// This function takes an `Arc<Client>` representing the connected client and performs the following actions:
    ///
    /// 1. Generates a new entity ID for the player.
    /// 2. Determines the player's gamemode (defaulting to Survival if not specified in configuration).
    /// 3. **(TODO: Select default from config)** Selects the world for the player (currently uses the first world).
    /// 4. Creates a new `Player` instance using the provided information.
    /// 5. Adds the player to the chosen world.
    /// 6. **(TODO: Config if we want increase online)** Optionally updates server listing information based on the player's configuration.
    ///
    /// # Arguments
    ///
    /// * `client`: An `Arc<Client>` representing the connected client.
    ///
    /// # Returns
    ///
    /// A tuple containing:
    ///
    /// - `Arc<Player>`: A reference to the newly created player object.
    /// - `Arc<World>`: A reference to the world the player was added to.
    ///
    /// # Note
    ///
    /// You still have to spawn the `Player` in a `World` to let them join and make them visible.
    pub(crate) fn load_player_world(
        &self,
        id: &uuid::Uuid,
    ) -> Option<(Arc<World>, Option<pumpkin_nbt::compound::NbtCompound>)> {
        let first_world = self.worlds.load().first().cloned()?;
        let Ok(Some(data)) = self.player_data_storage.load_data(id) else {
            return Some((self.spawn_world(), None));
        };
        let Some(dimension_key) = data.get_string("Dimension") else {
            return Some((first_world, Some(data)));
        };
        // The worlds first: plugins can add some with dimensions of their own.
        let world_name = data.get_string(crate::entity::player::SAVED_WORLD_NAME);
        let worlds = self.worlds.load();
        let saved_world = worlds
            .iter()
            .filter(|world| world.dimension.minecraft_name == dimension_key)
            .find(|world| world_name.is_some_and(|name| name == world.get_world_name()))
            .or_else(|| {
                worlds
                    .iter()
                    .find(|world| world.dimension.minecraft_name == dimension_key)
            })
            .cloned();
        if let Some(world) = saved_world {
            return Some((world, Some(data)));
        }
        let Some(dimension) = Dimension::from_name(dimension_key) else {
            warn!("No world has the dimension {dimension_key} of the player data");
            return Some((first_world, Some(data)));
        };
        Some((self.get_world_from_dimension(dimension), Some(data)))
    }

    pub fn add_player(
        self: &Arc<Self>,
        client: Arc<ClientPlatform>,
        profile: GameProfile,
        config: Option<PlayerConfig>,
    ) -> Option<(Arc<Player>, Arc<World>)> {
        let gamemode = self
            .defaultgamemode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .gamemode;

        let (world, nbt) = self.load_player_world(&profile.id)?;

        let player = Player::new(
            client,
            profile,
            config.clone().unwrap_or_default(),
            &world,
            gamemode,
        );

        if let Some(nbt_data) = nbt {
            NBTStorage::read_nbt_non_mut(&player, &nbt_data);
            // The data file itself proves this is a returning player. Older Bedrock
            // sessions could persist HasPlayedBefore as false and mask a valid Pos.
            player.has_played_before.store(true, Ordering::Relaxed);
            player.keep_unknown_tags(&nbt_data);
        }
        self.player_data_storage.load_statistics(&player);

        // Wrap in Arc after data is loaded
        let player = Arc::new(player);
        // Joining already sends play packets, which must reach `PacketSentEvent` for translation.
        player.client.set_player(&player);
        let player_clone = player.clone();
        self.spawn_task(async move {
            let properties = player_clone.gameprofile.properties.load().clone();
            if let Some(mut skin) = Player::fetch_skin(&properties).await {
                if skin.skin_id == "Standard_Custom" {
                    let skin_id = format!("luxurious:{}", player_clone.gameprofile.id);
                    skin.skin_id.clone_from(&skin_id);
                    skin.full_id = skin_id;
                }
                player_clone.bedrock_skin.store(Arc::new(skin));
            }
        });
        {
            let mut advancements = player
                .advancements
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Err(e) = advancements.load() {
                warn!("Error loading player {}: {e}", player.gameprofile.id);
            }
            advancements.player = Arc::downgrade(&player);
        };
        player.restore_recipes_from_advancements();

        let entity: Arc<dyn crate::entity::EntityBase> = player.clone();
        let spawn_world = world.clone();
        spawn_world.with_unplaced_entity(&entity, || self.admit_new_player(player, world, config))
    }

    fn admit_new_player(
        self: &Arc<Self>,
        player: Arc<Player>,
        world: Arc<World>,
        config: Option<PlayerConfig>,
    ) -> Option<(Arc<Player>, Arc<World>)> {
        send_cancellable_blocking! {{
            self;
            &mut PlayerLoginEvent::new(player.clone(), TextComponent::text("You have been kicked from the server"));
            'after: {
                player.screen_handler_sync_handler.store_player(Arc::downgrade(&player) as _);
                if !self.admit_player(&world, &player) {
                    player.kick(DisconnectReason::Shutdown, &TextComponent::text("Server stopped"));
                    player.client.clear_player();
                    return None;
                }
                Some({
                    if player.client.should_persist_player_data() {
                        let mut user_cache = self
                            .data
                            .user_cache
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        user_cache.upsert(player.gameprofile.id, player.gameprofile.name.clone());
                    }

                    // TODO: Config if we want increase online
                    if let Some(config) = config {
                        // TODO: Config so we can also just ignore this hehe
                        if config.server_listing {
                            self.listing
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .add_player(&player);
                        }
                    }

                    let player_dto = crate::net::management::dto::PlayerDto::new(
                        Some(player.gameprofile.id),
                        Some(player.gameprofile.name.clone()),
                    );
                    self.management_hub.broadcast_player_joined(&player_dto);

                    (player, world)
                })
            }

            'cancelled: {
                player.kick(DisconnectReason::Kicked, &event.kick_message);
                player.client.clear_player();
                None
            }
        }}
    }

    /// Admits a simulated player whose profile and state are discarded on disconnect.
    pub async fn spawn_simulated_player(
        self: &Arc<Self>,
        world: &Arc<World>,
        name: &str,
        position: Vector3<f64>,
        gamemode: GameMode,
    ) -> Result<Arc<SimulatedPlayer>, String> {
        self.spawn_simulated_player_with_persistence(world, name, position, gamemode, false)
            .await
    }

    /// Admits a simulated player with optional persistence.
    ///
    /// Persistent players use a stable UUID based on their name and restore saved data, subject
    /// to the server's save settings. The supplied world and position are used on each spawn.
    #[expect(clippy::too_many_lines, reason = "one admission, step by step")]
    pub async fn spawn_simulated_player_with_persistence(
        self: &Arc<Self>,
        world: &Arc<World>,
        name: &str,
        position: Vector3<f64>,
        gamemode: GameMode,
        persistent: bool,
    ) -> Result<Arc<SimulatedPlayer>, String> {
        if name.is_empty() || name.len() > 16 || name.chars().any(char::is_control) {
            return Err("Invalid simulated player name".to_string());
        }
        if !position.x.is_finite() || !position.y.is_finite() || !position.z.is_finite() {
            return Err("Invalid simulated player position".to_string());
        }
        if !self
            .worlds
            .load()
            .iter()
            .any(|candidate| Arc::ptr_eq(candidate, world))
        {
            return Err("Simulated player world is not loaded by this server".to_string());
        }
        let id = if persistent {
            uuid::Uuid::new_v3(
                &uuid::Uuid::NAMESPACE_OID,
                format!("pumpkin:simulated_player:{}", name.to_ascii_lowercase()).as_bytes(),
            )
        } else {
            uuid::Uuid::new_v4()
        };
        // As a network login (s12t fix): refused while online; a leave still saving is waited
        // for, so its files are read once they are written; one login of a UUID at a time
        // reads its files and gets registered (a second one then finds the player online).
        if self.is_name_registered(name) {
            return Err(format!("Player '{name}' is already online"));
        }
        let join = match self
            .player_data_storage
            .begin_join(id, Some(name), self.join_wait(), || {
                self.registered_player(id).is_some() || self.is_name_registered(name)
            })
            .await
        {
            Ok(join) => join,
            Err(crate::data::player_server::JoinRefused::Online) => {
                return Err(format!("Player '{name}' is already online"));
            }
            Err(crate::data::player_server::JoinRefused::Busy) => {
                return Err(format!(
                    "Player '{name}' cannot join now: its previous session is still closing"
                ));
            }
        };
        let profile = GameProfile {
            id,
            name: name.to_string(),
            properties: ArcSwap::new(Arc::new(Vec::new())),
            profile_actions: None,
        };
        let config = PlayerConfig {
            server_listing: false,
            ..PlayerConfig::default()
        };
        let mut player = Player::new(
            Arc::new(ClientPlatform::simulated_player(persistent)),
            profile,
            config.clone(),
            world,
            gamemode,
        );
        if persistent {
            let server = self.clone();
            player = self
                .runtime
                .spawn_blocking(move || {
                    if let Ok(Some(mut data)) = server.player_data_storage.load_data(&id) {
                        player.read_nbt(&mut data);
                        player.keep_unknown_tags(&data);
                    }
                    server.player_data_storage.load_statistics(&player);
                    let mut advancements = player
                        .advancements
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Err(error) = advancements.load() {
                        warn!("Error loading player {id}: {error}");
                    }
                    drop(advancements);
                    player
                })
                .await
                .map_err(|error| format!("Failed to load simulated player: {error}"))?;
        }
        if self.get_player_by_name(name).is_some() {
            return Err(format!("Player '{name}' is already online"));
        }
        let player = Arc::new(player);
        player.tab_list_listed.store(false, Ordering::Relaxed);
        player.living_entity.entity.set_pos(position);
        player.has_played_before.store(true, Ordering::Relaxed);
        player.on_screen_handler_opened(&player.player_screen_handler);
        player
            .advancements
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .player = Arc::downgrade(&player);

        let admitted = self.admit_new_player(player, world.clone(), Some(config));
        drop(join);
        let Some((player, world)) = admitted else {
            return Err("Simulated player login was cancelled".to_string());
        };
        world.announce_player_join(&player, self).await;
        Ok(Arc::new(SimulatedPlayer::new(player, Arc::downgrade(self))))
    }

    pub(crate) async fn disconnect_simulated_player(
        self: &Arc<Self>,
        player: &Arc<Player>,
    ) -> Result<(), String> {
        if !player
            .world()
            .get_player_by_uuid(player.gameprofile.id)
            .is_some_and(|current| Arc::ptr_eq(&current, player))
        {
            return Ok(());
        }
        let _leave = self.player_data_storage.begin_leave(player.gameprofile.id);
        player.remove().await;
        self.remove_player(player);
        if !player.client.should_persist_player_data() {
            return Ok(());
        }

        self.save_leaving_player(player)
            .await
            .map_err(|error| format!("Failed to save simulated player data: {error}"))?;
        self.advancement_manager
            .save_player(player)
            .map_err(|error| format!("Failed to save simulated player advancements: {error}"))
    }

    pub fn remove_player(&self, player: &Player) {
        let player_dto = crate::net::management::dto::PlayerDto::new(
            Some(player.gameprofile.id),
            Some(player.gameprofile.name.clone()),
        );
        self.management_hub.broadcast_player_left(&player_dto);

        // TODO: Config if we want decrease online
        self.listing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove_player(player);
        self.forget_player(player);
    }

    /// Adds player to the server's players and to `world` unless shutdown already closed
    /// admission.
    pub(crate) fn admit_player(self: &Arc<Self>, world: &World, player: &Arc<Player>) -> bool {
        // Region mode (S12, FINAL §3.11 "join"): the player enters the lists inside a core root
        // that borrowed the region owning its chunk, so it appears between two elements of that
        // region (or, if no region owns the chunk yet, a region born meanwhile is born lent to
        // this root). From the next tick on it is that region's player. `global`: as before.
        if world.region_quit_server().is_some()
            && let Some(world_arc) = world.weak_self().and_then(|weak| weak.upgrade())
        {
            let chunk = player.living_entity.entity.chunk_pos.load();
            return self.plugin_manager.run_as_core_root(self, || {
                let _ = regions::access::ensure(
                    regions::access::Target::Chunk(world_arc, chunk),
                    regions::access::Access::Write,
                );
                self.admit_player_now(world, player)
            });
        }
        self.admit_player_now(world, player)
    }

    /// [`Self::admit_player`] without the region-mode root.
    fn admit_player_now(&self, world: &World, player: &Arc<Player>) -> bool {
        let closed = self
            .admission_closed
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *closed {
            return false;
        }
        // The server's players first, as in vanilla's `PlayerList.placeNewPlayer`, which adds
        // the player there before the level does.
        self.players.rcu(|players| {
            let mut players = (**players).clone();
            players.push(player.clone());
            players
        });
        let admitted = world.add_player(player).is_ok();
        if !admitted {
            self.forget_player(player);
        }
        admitted
    }

    /// Takes `player` out of the server's players.
    fn forget_player(&self, player: &Player) {
        self.players.rcu(|players| {
            players
                .iter()
                .filter(|other| !std::ptr::eq(other.as_ref(), player))
                .cloned()
                .collect::<Vec<_>>()
        });
    }

    /// Refuses all later joins. Returns once every join in progress is in a world
    /// Whether [`Self::close_admission`] ran (the server stops).
    pub(crate) fn is_admission_closed(&self) -> bool {
        *self
            .admission_closed
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn close_admission(&self) {
        *self
            .admission_closed
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
    }

    /// Asks this server to stop: the ticker ends and a standalone server stops accepting
    /// connections and shuts down.
    pub fn stop(&self) {
        self.stop_token.cancel();
    }

    /// Builds the region loops when `[world.regions] mode = "regions"` and the section is valid
    /// (the worlds then run in region scope, `World::enable_regions_from_config`).
    fn install_region_loops(self: &Arc<Self>) {
        use pumpkin_config::world::RegionMode;
        let config = &self.advanced_config.world.regions;
        if config.mode != RegionMode::Regions || config.validate().is_err() {
            return;
        }
        let loops = regions::scheduler::RegionLoops::new(
            Arc::downgrade(self),
            regions::scheduler::LoopConfig::from_config(config),
        );
        if self.region_loops.set(Arc::new(loops)).is_ok() {
            self.register_regions_command();
        }
    }

    /// Adds `/regions` to the command tree once the server has region loops (S11 FIX): `global`
    /// mode keeps today's tree, and plugins loaded later can take the name.
    fn register_regions_command(&self) {
        let registry = &self.permission_manager.registry;
        self.command_dispatcher.rcu(|dispatcher| {
            let mut dispatcher = (**dispatcher).clone();
            crate::command::commands::regions::register(&mut dispatcher, registry);
            Arc::new(dispatcher)
        });
    }

    /// Installs region loops with `config` (tests; a server built in `global` gets them
    /// here). False if the server has loops already.
    pub fn set_region_loops(self: &Arc<Self>, config: regions::scheduler::LoopConfig) -> bool {
        let installed = self
            .region_loops
            .set(Arc::new(regions::scheduler::RegionLoops::new(
                Arc::downgrade(self),
                config,
            )))
            .is_ok();
        if installed {
            self.register_regions_command();
        }
        installed
    }

    /// The region loops, in `regions` mode.
    #[must_use]
    pub fn region_loops(&self) -> Option<&Arc<regions::scheduler::RegionLoops>> {
        self.region_loops.get()
    }

    /// Whether the regions tick on their own loops in this G tick (S9).
    #[must_use]
    pub fn regions_free(&self) -> bool {
        self.region_loops.get().is_some_and(|loops| loops.is_free())
    }

    /// Stops and joins the region loops (shutdown, FINAL §3.12 step 2): every driver finishes
    /// the tick it is in. Returns the regions whose driver did not end in time.
    pub fn stop_region_loops(&self) -> Vec<regions::regionizer::RegionId> {
        self.region_loops
            .get()
            .map(|loops| loops.stop())
            .unwrap_or_default()
    }

    pub async fn shutdown(&self) {
        self.shutdown_prelude().await;

        info!("Starting worlds");
        for world in self.worlds.load().iter() {
            world.shutdown().await;
        }
        self.shutdown_epilogue();
    }

    /// [`Self::shutdown`] with the final save cut in region mode (FINAL §3.12 step 4, S12);
    /// [`Self::shutdown`] itself without a cut.
    pub(crate) async fn shutdown_saving(self: &Arc<Self>) {
        if !self.saves_take_cut() {
            return self.shutdown().await;
        }
        self.shutdown_prelude().await;

        info!("Starting worlds");
        self.shutdown_worlds_cut().await;
        self.shutdown_epilogue();
    }

    async fn shutdown_prelude(&self) {
        self.management_hub.broadcast_server_stopping();

        server_test_manager::stop_game_tests(self);
        self.game_test_driver.shutdown().await;

        self.tasks.close();
        debug!("Awaiting tasks for server");
        self.tasks.wait().await;
        debug!("Done awaiting tasks for server");
        // vpsand: a portal copy still queued enters its world before the worlds save.
        for arrival in self.take_portal_arrivals() {
            crate::entity::arrive_through_portal_now(&arrival.entity, arrival.transition);
        }
        // sandfix: and one handed between free region loops.
        for copy in crate::entity::region_portal::take_all() {
            crate::entity::arrive_through_portal_now(&copy.entity, copy.transition);
        }
    }

    fn shutdown_epilogue(&self) {
        // then lets save the world info

        if let Err(err) = self.save_world_info() {
            error!("Failed to save world info: {err}");
        }
        info!("Completed worlds");
    }

    /// Broadcasts a packet to all players in all worlds.
    ///
    /// This function sends the specified packet to every connected player in every world managed by the server.
    ///
    /// # Arguments
    ///
    /// * `packet`: A reference to the packet to be broadcast. The packet must implement the `ClientPacket` trait.
    pub fn broadcast_packet_all<P: ClientPacket>(&self, packet: &P) {
        for world in self.worlds.load().iter() {
            world.broadcast_packet_all(packet);
        }
    }

    /// Broadcasts custom server links to all players on the server.
    pub fn broadcast_server_links(&self, links: &[pumpkin_protocol::Link<'_>]) {
        let packet = pumpkin_protocol::java::client::play::CPlayServerLinks::new(links);
        self.broadcast_packet_all(&packet);
    }

    pub fn broadcast_tab_list_header_footer(&self, header: &TextComponent, footer: &TextComponent) {
        let packet = CTabList::new(header, footer);
        for world in self.worlds.load().iter() {
            for player in world.players.load().iter() {
                *player
                    .tab_list_header
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = header.clone();
                *player
                    .tab_list_footer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = footer.clone();
            }
            world.broadcast_packet_all(&packet);
        }
    }

    pub fn broadcast_message(
        self: &Arc<Self>,
        message: &TextComponent,
        sender_name: &TextComponent,
        chat_type: u8,
        target_name: Option<&TextComponent>,
    ) {
        let mut event = ServerBroadcastEvent::new(message.clone(), sender_name.clone());
        event = self.plugin_manager.fire_blocking(self, event);
        if !event.cancelled {
            let text = crate::net::chat::decorate_chat(
                chat_type,
                &event.message,
                &event.sender,
                target_name,
            );
            info!("[Not Secure] {}", text.to_pretty_console());
            for world in self.worlds.load().iter() {
                world.broadcast_message(&event.message, &event.sender, chat_type, target_name);
            }
        }
    }

    pub fn broadcast_chat_message(
        self: &Arc<Self>,
        message: &crate::net::chat::PlayerChatMessage,
        is_filtered: impl Fn(&crate::entity::player::Player) -> bool,
        sender_player: Option<&Arc<crate::entity::player::Player>>,
        chat_type: pumpkin_protocol::codec::var_int::VarInt,
        sender_name: &TextComponent,
        target_name: Option<&TextComponent>,
    ) {
        for world in self.worlds.load().iter() {
            world.broadcast_chat_message(
                message,
                &is_filtered,
                sender_player,
                chat_type,
                sender_name,
                target_name,
            );
        }
    }

    /// Gets the current difficulty of the server.
    pub fn get_difficulty(&self) -> Difficulty {
        self.level_info.load().difficulty
    }

    /// Sets the difficulty of the server.
    ///
    /// This function updates the difficulty level of the server and broadcasts the change to all players.
    /// It also iterates through all worlds to ensure the difficulty is applied consistently.
    /// If `force_update` is `Some(true)`, the difficulty will be set regardless of the current state.
    /// If `force_update` is `Some(false)` or `None`, the difficulty will only be updated if it is not locked.
    ///
    /// # Arguments
    ///
    /// * `difficulty`: The new difficulty level to set. This should be one of the variants of the `Difficulty` enum.
    /// * `force_update`: An optional boolean that, if set to `Some(true)`, forces the difficulty to be updated even if it is currently locked.
    ///
    /// # Note
    ///
    /// This function does not handle the actual mob spawn options update, which is a TODO item for future implementation.
    pub fn set_difficulty(&self, difficulty: Difficulty, force_update: bool) {
        let current_info = self.level_info.load();
        if current_info.difficulty_locked && !force_update {
            return;
        }

        let new_difficulty = if self.basic_config.hardcore {
            Difficulty::Hard
        } else {
            difficulty
        };

        let mut new_info = (**current_info).clone();

        new_info.difficulty = new_difficulty;
        let locked = new_info.difficulty_locked;
        self.level_info.store(Arc::new(new_info));

        for world in self.worlds.load().iter() {
            world.set_difficulty(new_difficulty);
            world.broadcast_editioned(
                &CChangeDifficulty::new(new_difficulty as u8, locked),
                &pumpkin_protocol::bedrock::client::CSetDifficulty {
                    difficulty: (new_difficulty as u32).into(),
                },
            );
        }
    }

    /// Sets the difficulty lock status of the server and broadcasts the update to all players.
    pub fn set_difficulty_locked(&self, locked: bool) {
        let current_info = self.level_info.load();
        let mut new_info = (**current_info).clone();
        new_info.difficulty_locked = locked;
        let difficulty = new_info.difficulty;
        self.level_info.store(Arc::new(new_info));

        for world in self.worlds.load().iter() {
            world.broadcast_editioned(
                &CChangeDifficulty::new(difficulty as u8, locked),
                &pumpkin_protocol::bedrock::client::CSetDifficulty {
                    difficulty: (difficulty as u32).into(),
                },
            );
        }
    }

    /// What a changed game rule means for the players, see vanilla
    /// `MinecraftServer.onGameRuleChanged`.
    /// Each world applies its own rules (worlds of plugins may have their own `level.dat`).
    pub fn apply_game_rule(&self, rule: &GameRule) {
        for world in self.worlds.load().iter() {
            let level_info = world.level_info.load();
            let rules = &level_info.game_rules;
            let players = world.players.load();
            let send_event = |event, value: bool| {
                World::broadcast_java_clients(
                    &CGameEvent::new(event, f32::from(u8::from(value))),
                    players.iter().filter_map(|player| player.client.java()),
                );
            };
            match rule {
                GameRule::ImmediateRespawn => {
                    send_event(GameEvent::EnabledRespawnScreen, rules.immediate_respawn);
                }
                GameRule::LimitedCrafting => {
                    send_event(GameEvent::LimitedCrafting, rules.limited_crafting);
                }
                GameRule::ReducedDebugInfo => {
                    let status = if rules.reduced_debug_info {
                        EntityStatus::ReducedDebugInfo
                    } else {
                        EntityStatus::FullDebugInfo
                    } as i8;
                    for player in players.iter() {
                        player.try_send_client_packet(
                            &pumpkin_protocol::java::client::play::CEntityStatus::new(
                                player.entity_id(),
                                status,
                            ),
                        );
                    }
                }
                GameRule::SpectatorsGenerateChunks => {
                    for player in players.iter().filter(|player| player.is_spectator()) {
                        player.update_chunk_tickets_for_gamemode();
                    }
                }
                _ => {}
            }
        }
    }

    /// Searches for a player by their username across all worlds.
    ///
    /// This function iterates through each world managed by the server and attempts to find a player with the specified username.
    /// If a player is found in any world, it returns an `Arc<Player>` reference to that player. Otherwise, it returns `None`.
    ///
    /// # Arguments
    ///
    /// * `name`: The username of the player to search for.
    ///
    /// # Returns
    ///
    /// An `Option<Arc<Player>>` containing the player if found, or `None` if not found.
    pub fn get_player_by_name(&self, name: &str) -> Option<Arc<Player>> {
        for world in self.worlds.load().iter() {
            if let Some(player) = world.get_player_by_name(name) {
                return Some(player);
            }
        }
        self.player_between_worlds(|player| player.gameprofile.name.eq_ignore_ascii_case(name))
    }

    /// The first player `wanted` takes of those that are online without being in a world's list,
    /// since they change worlds. Not one that quits: what it is given now would not be saved.
    fn player_between_worlds(&self, wanted: impl Fn(&Player) -> bool) -> Option<Arc<Player>> {
        self.players
            .load()
            .iter()
            .find(|player| {
                wanted(player)
                    && !player.living_entity.entity.is_removed()
                    && !self.player_data_storage.is_leaving(&player.gameprofile.id)
            })
            .cloned()
    }

    pub fn get_players_by_ip(&self, ip: IpAddr) -> Vec<Arc<Player>> {
        let mut players = Vec::<Arc<Player>>::new();

        for world in self.worlds.load().iter() {
            for player in world.players.load().iter() {
                if player.client.remote_ip() == Some(ip) {
                    players.push(player.clone());
                }
            }
        }

        players
    }

    /// Returns all players from all worlds, in vanilla `PlayerList.getPlayers()` order: the
    /// order they joined, a respawned player last (see [`Self::move_player_to_end`]).
    pub fn get_all_players(&self) -> Vec<Arc<Player>> {
        let mut in_worlds = Vec::<Arc<Player>>::new();
        for world in self.worlds.load().iter() {
            in_worlds.extend(world.players.load().iter().cloned());
        }
        // Membership by identity, one set each way (not a scan per player).
        let key = |player: &Arc<Player>| Arc::as_ptr(player) as usize;
        let world_set: rustc_hash::FxHashSet<usize> = in_worlds.iter().map(key).collect();
        let server_list = self.players.load();
        let mut players: Vec<Arc<Player>> = server_list
            .iter()
            .filter(|player| world_set.contains(&key(player)))
            .cloned()
            .collect();
        if players.len() < in_worlds.len() {
            // Players a world holds without the server list (tests that add them directly).
            let server_set: rustc_hash::FxHashSet<usize> = server_list.iter().map(key).collect();
            players.extend(
                in_worlds
                    .into_iter()
                    .filter(|player| !server_set.contains(&key(player))),
            );
        }
        players
    }

    /// Vanilla `PlayerList.respawn`: the respawned player goes to the end of the player list.
    pub(crate) fn move_player_to_end(&self, player: &Arc<Player>) {
        self.players.rcu(|players| {
            if !players.iter().any(|other| Arc::ptr_eq(other, player)) {
                return (**players).clone();
            }
            let mut moved: Vec<Arc<Player>> = players
                .iter()
                .filter(|other| !Arc::ptr_eq(other, player))
                .cloned()
                .collect();
            moved.push(player.clone());
            moved
        });
    }

    pub fn for_each_player<F>(&self, mut f: F)
    where
        F: FnMut(&Arc<Player>),
    {
        let worlds = self.worlds.load();

        for world in worlds.iter() {
            let players = world.players.load();
            for player in players.iter() {
                f(player);
            }
        }
    }

    /// Returns a random player from any of the worlds, or `None` if all worlds are empty.
    pub fn get_random_player(&self) -> Option<Arc<Player>> {
        let players = self.get_all_players();
        players.choose(&mut rand::rng()).map(Arc::<_>::clone)
    }

    /// The player of UUID `id` in the server's players (s12t review fix): unlike the world
    /// lists, they hold a player from its admission until its quit ended, also while it
    /// changes worlds (a respawn into another dimension leaves the old world's list before it
    /// enters the new one). Logins ask this one, so none gets in during such a change.
    pub fn registered_player(&self, id: uuid::Uuid) -> Option<Arc<Player>> {
        self.players
            .load()
            .iter()
            .find(|player| player.gameprofile.id == id)
            .cloned()
            .or_else(|| self.get_player_by_uuid(id))
    }

    /// Whether a player named `name` (case ignored) is in the server's players or a world's
    /// ([`Self::registered_player`]).
    pub fn is_name_registered(&self, name: &str) -> bool {
        self.players
            .load()
            .iter()
            .any(|player| player.gameprofile.name.eq_ignore_ascii_case(name))
            || self.get_player_by_name(name).is_some()
    }

    /// How long a login started by the caller waits for a leave or another login of the same
    /// player ([`crate::data::player_server::ServerPlayerData::begin_join`], s12t review fix): not
    /// at all from a plugin chain that holds the main token (a callback of that very leave or
    /// login would wait for itself), else [`crate::data::player_server::JOIN_WAIT`].
    pub(crate) fn join_wait(&self) -> Duration {
        if self
            .plugin_manager
            .core_roots()
            .is_some_and(|roots| roots.holds_main_token())
        {
            Duration::ZERO
        } else {
            crate::data::player_server::JOIN_WAIT
        }
    }

    /// Finds a world by its own name (`world_nether`), else by its folder or dimension.
    #[must_use]
    pub fn find_world_by_name<'a>(worlds: &'a [Arc<World>], name: &str) -> Option<&'a Arc<World>> {
        worlds
            .iter()
            .find(|world| world.unique_name() == name)
            .or_else(|| {
                worlds.iter().find(|world| {
                    world.get_world_name() == name || world.dimension.minecraft_name == name
                })
            })
    }

    /// Sets whether players see an entity that no plugin hid from them or showed to them, like
    /// Bukkit `Entity.setVisibleByDefault`, and updates their clients.
    pub fn set_entity_visible_by_default(&self, entity: uuid::Uuid, visible: bool) {
        let worlds = self.worlds.load();
        let Some((world, tracked)) = worlds
            .iter()
            .find_map(|world| Some((world, world.tracked_entity_by_uuid(entity)?)))
        else {
            crate::entity::visibility::set_visible_by_default(entity, visible);
            return;
        };
        let players = world.players.load();
        let changing: Vec<_> = players
            .iter()
            .filter(|viewer| viewer.gameprofile.id != entity && viewer.can_see(&entity) != visible)
            .collect();
        crate::entity::visibility::set_visible_by_default(entity, visible);
        if let Some(player) = players
            .iter()
            .find(|player| player.gameprofile.id == entity)
        {
            // The client needs the tab list entry before the entity.
            for viewer in changing {
                if viewer.can_see(&entity) == visible {
                    World::send_player_list_entry_to(player, viewer, visible);
                }
            }
        }
        tracked.update_players(players.as_ref(), world);
    }

    /// Searches for a player by their UUID across all worlds.
    ///
    /// This function iterates through each world managed by the server and attempts to find a player with the specified UUID.
    /// If a player is found in any world, it returns an `Arc<Player>` reference to that player. Otherwise, it returns `None`.
    ///
    /// # Arguments
    ///
    /// * `id`: The UUID of the player to search for.
    ///
    /// # Returns
    ///
    /// An `Option<Arc<Player>>` containing the player if found, or `None` if not found.
    pub fn get_player_by_uuid(&self, id: uuid::Uuid) -> Option<Arc<Player>> {
        for world in self.worlds.load().iter() {
            if let Some(player) = world.get_player_by_uuid(id) {
                return Some(player);
            }
        }
        self.player_between_worlds(|player| player.gameprofile.id == id)
    }

    /// Counts connected players across all worlds, excluding simulated players.
    ///
    /// This function iterates through each world and counts connected network players.
    ///
    /// # Returns
    ///
    /// The number of connected network players.
    pub fn get_player_count(&self) -> usize {
        let mut counted = rustc_hash::FxHashSet::default();
        let mut count = |players: &[Arc<Player>]| {
            for player in players {
                if !matches!(player.client.as_ref(), ClientPlatform::SimulatedPlayer(_)) {
                    counted.insert(player.gameprofile.id);
                }
            }
        };
        for world in self.worlds.load().iter() {
            count(&world.players.load());
        }
        // Those that change worlds at the moment.
        self.players
            .load()
            .iter()
            .filter(|player| {
                !player.living_entity.entity.is_removed()
                    && !self.player_data_storage.is_leaving(&player.gameprofile.id)
            })
            .for_each(|player| count(std::slice::from_ref(player)));
        counted.len()
    }

    /// Similar to [`Server::get_player_count`] >= n, but may be more efficient since it stops its iteration through all worlds as soon as n players were found.
    pub fn has_n_players(&self, n: usize) -> bool {
        let mut count = 0;
        for world in self.worlds.load().iter() {
            count += world
                .players
                .load()
                .iter()
                .filter(|player| {
                    !matches!(player.client.as_ref(), ClientPlatform::SimulatedPlayer(_))
                })
                .count();
            if count >= n {
                return true;
            }
        }
        false
    }

    /// Returns the maximum number of players allowed on the server.
    #[must_use]
    pub const fn max_players(&self) -> u32 {
        self.advanced_config.networking.java.max_players
    }

    /// Starts the background update check, if `[update_checker]` is enabled and has a `url`.
    pub fn start_update_checker(self: &Arc<Self>) {
        crate::update_checker::start_update_checker(self);
    }

    /// Notifies a joining player in chat if they are an operator and a Luxurious update is available.
    pub fn notify_update_if_op(&self, player: &Player) {
        crate::update_checker::notify_update_if_op(self, player);
    }

    /// Generates a new container id.
    pub fn new_container_id(&self) -> u32 {
        self.container_id.fetch_add(1, Ordering::SeqCst)
    }

    /// Generates a new map id.
    pub fn next_map_id(&self) -> i32 {
        let mut id = self.map_id.fetch_add(1, Ordering::SeqCst);
        // The last id can be lost or older than the maps, for example in a restored backup.
        while self.map_manager.is_taken(id) {
            id = self.map_id.fetch_add(1, Ordering::SeqCst);
        }
        self.level_info.rcu(|level_info| {
            let mut new_level_info = (**level_info).clone();
            new_level_info.map_id = self.map_id.load(Ordering::SeqCst);
            new_level_info
        });
        id
    }

    /// Adds a map and returns its id.
    pub fn create_map(&self, map: MapData) -> i32 {
        let id = self.next_map_id();
        self.map_manager.create_map(id, map);
        id
    }

    pub const fn get_branding(&self) -> CPluginMessage<'_> {
        self.branding.get_branding()
    }

    pub const fn get_status(&self) -> &std::sync::Mutex<CachedStatus> {
        &self.listing
    }

    async fn get_or_init_key_store(&self) -> &Arc<KeyStore> {
        self.key_store
            .get_or_init(|| async {
                let (tx, rx) = tokio::sync::oneshot::channel();
                self.compute_pool.spawn(move || {
                    let _ = tx.send(Arc::new(KeyStore::new()));
                });
                rx.await.unwrap_or_else(|_| Arc::new(KeyStore::new()))
            })
            .await
    }

    pub async fn encryption_request<'a>(
        &'a self,
        verification_token: &'a [u8; 4],
        should_authenticate: bool,
    ) -> CEncryptionRequest<'a> {
        self.get_or_init_key_store().await.encryption_request(
            "",
            verification_token,
            should_authenticate,
        )
    }

    pub async fn decrypt(&self, data: &[u8]) -> Result<Vec<u8>, EncryptionError> {
        let key_store = self.get_or_init_key_store().await.clone();
        let data = data.to_vec();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.compute_pool.spawn(move || {
            let _ = tx.send(key_store.decrypt(&data));
        });
        rx.await.map_err(|_| EncryptionError::FailedDecrypt)?
    }

    pub fn digest_secret(&self, secret: &[u8]) -> String {
        self.key_store.get().map_or_else(
            || KeyStore::new().get_digest(secret),
            |key_store| key_store.get_digest(secret),
        )
    }

    /// Vanilla `ServerCommonPacketListenerImpl.suspendFlushing`. Returns the suspended players.
    fn suspend_player_flushes(&self) -> Vec<Arc<Player>> {
        let mut suspended = Vec::new();
        self.for_each_player(|player| {
            if let Some(java) = player.client.java() {
                java.suspend_flushing();
                suspended.push(player.clone());
            }
        });
        suspended
    }

    /// Vanilla `resumeFlushing` / `Connection.flushChannel` at tick end (~50ms).
    /// Resumes the suspended set, not a fresh world scan
    /// off-tick respawn or world change can leave a player in no world's list at tick end.
    fn resume_player_flushes(suspended: &[Arc<Player>]) {
        for player in suspended {
            if let Some(java) = player.client.java() {
                java.resume_flushing();
            }
        }
    }

    /// Main server tick method. This now handles both player/network ticking (which always runs)
    /// and world/game logic ticking (which is affected by freeze state).
    pub fn tick(self: &Arc<Self>) {
        self.simulation_pool.install(|| {
            // Containers the plugin tick-start tasks changed (Paper `mainThreadHeartbeat`).
            crate::block::entities::output_signal::flush_output_signal_queue_in(
                &self.worlds.load(),
            );
            let free = self.regions_free();
            // Do not flush mid-tick; `Flush` is `flushChannel`. Region loops hold the flushes of
            // their own players for their own ticks.
            let suspended = if free {
                Vec::new()
            } else {
                self.suspend_player_flushes()
            };
            if self.tick_rate_manager.runs_game_elements() {
                self.tick_worlds();
                // Always run player and network ticking, even when game is frozen
            } else {
                self.sync_game_time();
                self.tick_players_and_network();
            }
            for _ in 0..self.tick_tasks.len() {
                let Some(task) = self.tick_tasks.pop() else {
                    break;
                };
                if free {
                    // The console's commands reach into regions that tick meanwhile: as a core
                    // root they borrow what they touch (FINAL §3.9).
                    self.plugin_manager.run_as_core_root(self, || task(self));
                } else {
                    task(self);
                }
                // A console `item replace` updates comparators at once, like vanilla `setChanged`.
                crate::block::entities::output_signal::flush_output_signal_queue_in(
                    &self.worlds.load(),
                );
            }
            self.map_manager.initialize_maps(self);
            self.flush_pending_block_updates();
            Self::resume_player_flushes(&suspended);
        });
    }

    /// vpsand: queues a portal copy whose destination is known, for [`Self::land_portal_arrivals`].
    /// Only for ticks inside the server tick (`global` and lockstep regions).
    pub(crate) fn queue_portal_arrival(
        &self,
        source: &World,
        entity: Arc<dyn crate::entity::EntityBase>,
        transition: crate::world::portal::TeleportTransition,
    ) {
        let source_index = self
            .worlds
            .load()
            .iter()
            .position(|world| std::ptr::eq(world.as_ref(), source))
            .unwrap_or(usize::MAX);
        let order = pumpkin_world::tick::order::next_entity_order().unwrap_or(u64::MAX);
        let seq = self.portal_arrival_seq.fetch_add(1, Ordering::Relaxed);
        self.portal_arrivals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(PortalArrival {
                key: (source_index, order, seq),
                entity,
                transition,
            });
    }

    /// vpsand: the portal copies queued by the level that just ticked enter their levels, in
    /// the order their entities ticked (vanilla adds each one during that entity's turn; the
    /// other levels do not tick meanwhile, so this is the same).
    fn land_portal_arrivals(self: &Arc<Self>) {
        for arrival in self.take_portal_arrivals() {
            crate::entity::arrive_through_portal(self, arrival.entity, arrival.transition);
        }
    }

    /// The queued portal copies in their order (empty almost always: one lock).
    fn take_portal_arrivals(&self) -> Vec<PortalArrival> {
        let mut arrivals = std::mem::take(
            &mut *self
                .portal_arrivals
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        arrivals.sort_by_key(|arrival| arrival.key);
        arrivals
    }

    /// Runs `task` at the end of the next tick, alone.
    pub fn run_in_tick(&self, task: impl FnOnce(&Arc<Self>) + Send + 'static) {
        self.tick_tasks.push(Box::new(task));
    }

    fn flush_pending_block_updates(&self) {
        let free = self.regions_free();
        for world in self.worlds.load().iter() {
            if free {
                // Regions on their own loops flush their changes at the end of their ticks.
                world.flush_world_block_updates();
            } else {
                world.flush_block_updates();
            }
        }
    }

    /// Ticks essential server functions that must run even when the game is frozen.
    /// This includes player ticking (network, keep-alives) and flushing world updates to clients.
    pub fn tick_players_and_network(self: &Arc<Self>) {
        let worlds = self.worlds.load();

        for world in worlds.iter() {
            if let Some(regions) = world.regions() {
                // Per region: its players' packets and player tick (FINAL §3.6).
                let regions = regions.clone();
                world.tick_regions_frozen(self, &regions);
                continue;
            }
            world.flush_block_updates();

            pumpkin_inventory::packet_lock::debug_assert_no_leaf_locks();
            let players = world.players.load();
            let packet_budget = crate::net::InboundBudget::default();
            world.par_player_turns(&players, |player| {
                player.process_inbound_packets(&packet_budget);
                // Also while frozen: a container a player changed reaches its comparators now.
                world.flush_output_signal_queue();
            });
            world.par_player_turns(&players, |player| {
                player.tick(self);
                world.flush_output_signal_queue();
            });
            world.waypoints.tick(world);
        }
    }

    /// Ticks the game logic for all worlds. This is the part that is affected by `/tick freeze`.
    pub fn tick_worlds(self: &Arc<Self>) {
        self.datapack_manager.tick_functions(self);

        self.plugin_manager.tick_loaders(self);
        for world in self.worlds.load().iter() {
            world
                .scheduled_functions
                .tick(self, world.get_world_age() + 1);
        }
        // Containers the tick functions changed update their comparators before the levels tick.
        crate::block::entities::output_signal::flush_output_signal_queue_in(&self.worlds.load());

        self.sync_game_time();

        let worlds = self.worlds.load();
        pumpkin_inventory::packet_lock::debug_assert_no_leaf_locks();
        if self.regions_free() {
            // The regions tick on their own loops; G runs each world's own part (S9).
            worlds.par_iter().for_each(|world| {
                world.tick_world_g(self);
            });
            // The autosave snapshot reads players of every region: one core root, taken only
            // when the snapshot is due (G must not wait for the main token every tick: while a
            // chain holds it, world time and the heartbeat would stop with G).
            // With autosave cuts the players are saved in them (s12t fix).
            let cut_saves_players = self.autosave_cut_saves_players();
            if cut_saves_players && self.player_data_storage.is_save_due() {
                static NOTED: std::sync::Once = std::sync::Once::new();
                NOTED.call_once(|| {
                    tracing::info!(
                        "save_player_cron_interval is not used: in region mode the players are \
                         saved with every autosave cut and every quit"
                    );
                });
            }
            if self.player_data_storage.is_save_due() && !cut_saves_players {
                self.plugin_manager
                    .run_as_core_root(self, || self.player_data_storage.tick(self));
            }
            // sandfix: free-loop portal copies no region will land (or overdue) travel on a task.
            crate::entity::region_portal::sweep(self);
            // vpsand: copies queued by a lockstep tick that a world ticked outside this loop
            // travel on as on free loops (nothing waits in the queue).
            for arrival in self.take_portal_arrivals() {
                let server = self.clone();
                self.spawn_task(async move {
                    crate::entity::arrive_through_portal_async_pub(
                        &server,
                        arrival.entity,
                        arrival.transition,
                    )
                    .await;
                });
            }
            return;
        }
        // Vanilla `tickChildren`: the levels tick one after another (overworld, nether, end).
        // vpsand: the portal copies a level sent (falling blocks) enter their level right after
        // it, so a copy into a later level ticks in this same tick, as after vanilla's
        // `addDuringTeleport`, and one into an earlier level first ticks in the next tick.
        for world in worlds.iter() {
            world.tick(self);
            self.land_portal_arrivals();
        }

        // Global tasks
        self.player_data_storage.tick(self);
    }

    /// Vanilla `tickChildren` "timeSync": every 20 ticks, also while frozen.
    /// Sync before `tickTime()`. `tick_count + 1` is this vanilla tick.
    fn sync_game_time(&self) {
        if self.tick_count.load(Ordering::Relaxed).wrapping_add(1) % 20 == 0
            && let Some(overworld) =
                self.worlds.load().iter().find(|world| {
                    world.dimension.minecraft_name == Dimension::OVERWORLD.minecraft_name
                })
        {
            if self.regions_free() {
                // Each free region syncs its own players at its own pace with its own time
                // (`World::tick_region_free`); G syncs the players no region ticks.
                overworld.send_game_time_sync_unowned(self);
            } else {
                overworld.force_game_time_synchronization(self);
            }
        }
    }

    /// Updates the tick time statistics with the duration of the last tick.
    pub fn update_tick_times(&self, tick_duration_nanos: i64) {
        let tick_count = self.tick_count.fetch_add(1, Ordering::Relaxed);
        self.tick_stats.record(tick_count, tick_duration_nanos);

        let target_tick_nanos = self.tick_rate_manager.nanoseconds_per_tick();
        let idle_nanos = target_tick_nanos.saturating_sub(tick_duration_nanos);

        let sample_slice = [
            tick_duration_nanos.max(target_tick_nanos),
            tick_duration_nanos,
            0,
            idle_nanos,
        ];
        let packet = pumpkin_protocol::java::client::play::CDebugSample::new(
            &sample_slice,
            pumpkin_protocol::codec::var_int::VarInt(0),
        );
        // S11 (FINAL §3.14): while the regions run free, a player a region ticks gets that
        // region's samples (`regions::stats::send_debug_sample`); G's go to the rest.
        let free = self.regions_free();
        for world in self.worlds.load().iter() {
            let players = world.players.load();
            let recipients = players
                .iter()
                .filter(|player| {
                    player.subscribed_debug_sample.load(Ordering::Relaxed)
                        && player.permission_lvl.load() >= pumpkin_util::PermissionLvl::Two
                        && (!free || !regions::stats::ticked_by_a_region(world, player))
                })
                .filter_map(|player| player.client.java());
            World::broadcast_java_clients(&packet, recipients);
        }
    }

    /// Gets the rolling average tick time over the last 100 ticks, in nanoseconds.
    pub fn get_average_tick_time_nanos(&self) -> i64 {
        self.tick_stats
            .average_nanos(self.tick_count.load(Ordering::Relaxed))
    }

    /// Returns the average Milliseconds Per Tick (MSPT).
    pub fn get_mspt(&self) -> f64 {
        let avg_nanos = self.get_average_tick_time_nanos();
        // Convert nanoseconds to decimal milliseconds
        avg_nanos as f64 / 1_000_000.0
    }

    /// Returns the Ticks Per Second (TPS).
    pub fn get_tps(&self) -> f64 {
        let mspt = self.get_mspt();
        if mspt <= 0.0 {
            return 0.0;
        }
        1000.0 / mspt
    }

    /// Returns a copy of the last 100 tick times.
    pub fn get_tick_times_nanos_copy(&self) -> [i64; 100] {
        self.tick_stats.times_nanos()
    }

    pub async fn register_service(self: &Arc<Self>, service_name: String) {
        let service_event =
            crate::plugin::api::events::server::service_register::ServiceRegisterEvent::new(
                service_name,
            );
        self.plugin_manager.fire(self, service_event).await;
    }

    pub async fn unregister_service(self: &Arc<Self>, service_name: String) {
        let service_event =
            crate::plugin::api::events::server::service_unregister::ServiceUnregisterEvent::new(
                service_name,
            );
        self.plugin_manager.fire(self, service_event).await;
    }

    pub async fn tab_complete(self: &Arc<Self>, buffer: String, completions: Vec<String>) {
        let tab_event = crate::plugin::api::events::server::tab_complete::TabCompleteEvent::new(
            buffer,
            completions,
        );
        self.plugin_manager.fire(self, tab_event).await;
    }

    pub async fn enable_plugin(self: &Arc<Self>, plugin_name: String) {
        let enable_event =
            crate::plugin::api::events::server::plugin_enable::PluginEnableEvent::new(plugin_name);
        self.plugin_manager.fire(self, enable_event).await;
    }

    pub async fn disable_plugin(self: &Arc<Self>, plugin_name: String) {
        let disable_event =
            crate::plugin::api::events::server::plugin_disable::PluginDisableEvent::new(
                plugin_name,
            );
        self.plugin_manager.fire(self, disable_event).await;
    }
}
