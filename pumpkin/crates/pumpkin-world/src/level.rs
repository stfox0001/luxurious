use crate::chunk_system::{ChunkListener, ChunkLoading, GenerationSchedule, LevelChannel};
use crate::generation::generator::WorldGenerator;
use crate::lighting::DynamicLightEngine;
use crate::world_info::{Generator, data_files::read_world_gen_settings};
use crate::{
    chunk::{
        ChunkData, ChunkEntityData, ChunkReadingError,
        io::{
            Dirtiable, FileIO, LoadedData,
            file_manager::{ChunkFileManager, LevelFileIO},
        },
        palette::has_random_ticking_fluid,
    },
    generation::get_world_gen_with_all_settings,
    tick::{FIRST_LIVE_TICK_ORDER, OrderedTick, ScheduledTick, TickPriority, order},
    world::WorldPortalExt,
};
use arc_swap::ArcSwap;
use crossbeam::queue::SegQueue;
use dashmap::{DashMap, Entry};
use pumpkin_config::{chunk::ChunkConfig, lighting::LightingEngineConfig, world::LevelConfig};
use pumpkin_data::biome::Biome;
use pumpkin_data::dimension::Dimension;
use pumpkin_data::{Block, BlockStateId, block_properties::has_random_ticks, fluid::Fluid};
use pumpkin_util::math::{position::BlockPos, vector2::Vector2};
use pumpkin_util::world_seed::Seed;
use rustc_hash::{FxBuildHasher, FxHashSet};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    thread,
};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, trace, warn};
// use tokio::runtime::Handle;
use tokio::{
    select,
    sync::{
        mpsc::{self, Receiver},
        oneshot,
    },
    task::JoinHandle,
};
use tokio_util::task::TaskTracker;

pub type SyncChunk = Arc<ChunkData>;
pub type SyncEntityChunk = Arc<ChunkEntityData>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadedChunkChange {
    Loaded(Vector2<i32>),
    Unloaded(Vector2<i32>),
}

/// Structure start and all of its piece bounding boxes reaching into a chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkStructureInfo {
    pub structure: pumpkin_data::structures::StructureKeys,
    pub start_chunk: Option<Vector2<i32>>,
    pub bounding_box: pumpkin_util::math::block_box::BlockBox,
    pub pieces: Vec<pumpkin_util::math::block_box::BlockBox>,
}

pub type ChunkSaver = LevelFileIO<ChunkData>;

pub type EntitySaver = LevelFileIO<ChunkEntityData>;

/// The `Level` module provides functionality for working with chunks within or outside a Minecraft world.
///
/// Key features include:
///
/// - **Chunk Loading:** Efficiently loads chunks from disk.
/// - **Chunk Caching:** Stores accessed chunks in memory for faster access.
/// - **Chunk Generation:** Generates new chunks on-demand using a specified `WorldGenerator`.
///
/// For more details on world generation, refer to the `WorldGenerator` module.
pub struct Level {
    pub seed: Seed,
    pub world_portal: ArcSwap<Option<Arc<dyn WorldPortalExt>>>,
    pub level_folder: Arc<LevelFolder>,
    pub lighting_config: LightingEngineConfig,

    /// Counts the number of ticks that have been scheduled for this world
    schedule_tick_counts: AtomicU64,
    running_block_ticks: std::sync::Mutex<FxHashSet<(BlockPos, pumpkin_data::BlockId)>>,

    // Chunks that are paired with chunk watchers. When a chunk is no longer watched, it is removed
    // from the loaded chunks map and sent to the underlying ChunkIO
    pub loaded_chunks: Arc<DashMap<Vector2<i32>, SyncChunk, FxBuildHasher>>,
    pub(crate) loaded_chunk_changes: Arc<SegQueue<LoadedChunkChange>>,
    loaded_entity_chunks: Arc<DashMap<Vector2<i32>, SyncEntityChunk, FxBuildHasher>>,
    /// Chunks held in memory whose stored data could not be read. What is loaded for them is
    /// freshly generated and must never be saved over the stored data.
    pub(crate) unreadable_chunks: dashmap::DashSet<Vector2<i32>, FxBuildHasher>,
    /// Chunks never saved again by this process (region mode, S12): those of a region whose tick
    /// did not end at shutdown. Their stored data is the last consistent save.
    save_excluded: dashmap::DashSet<Vector2<i32>, FxBuildHasher>,
    /// Whether [`Self::save_excluded`] has an entry (one load on every chunk save otherwise).
    any_save_excluded: AtomicBool,
    pub chunks_with_scheduled_ticks: Arc<dashmap::DashSet<Vector2<i32>>>,
    pub chunk_loading: Mutex<ChunkLoading>,

    chunk_watchers: Arc<DashMap<Vector2<i32>, usize>>,

    pub chunk_saver: Arc<ChunkSaver>,
    entity_saver: Arc<EntitySaver>,

    pub world_gen: ArcSwap<WorldGenerator>,

    /// Handles runtime lighting updates
    pub light_engine: DynamicLightEngine,

    /// Tracks tasks associated with this world instance
    tasks: TaskTracker,
    pub rt_handle: OnceLock<tokio::runtime::Handle>,
    pub chunk_system_tasks: TaskTracker,
    /// Notification that interrupts tasks for shutdown
    pub cancel_token: CancellationToken,

    pub shut_down_chunk_system: AtomicBool,
    /// Region mode shutdown (`pumpkin-core` `gen_entities`): no new Spawn-stage generation
    /// task starts once set ([`Self::pause_spawn_stage`]).
    spawn_stage_paused: AtomicBool,
    /// Spawn-stage generation tasks between their start and the end of their worker job.
    spawn_stage_in_flight: Arc<AtomicUsize>,
    pub should_save: AtomicBool,
    pub should_unload: AtomicBool,
    /// Whether periodic autosaving is enabled. Toggled by `/save-off` and `/save-on`;
    /// a manual `/save-all` still saves while this is `false`.
    pub save_enabled: AtomicBool,
    /// Number of ticks between autosave checks. If 0, autosave is disabled.
    pub autosave_ticks: u64,

    pending_entity_generations: Arc<DashMap<Vector2<i32>, Vec<oneshot::Sender<SyncEntityChunk>>>>,

    pub level_channel: Arc<LevelChannel>,
    pub thread_tracker: Mutex<Vec<thread::JoinHandle<()>>>,
    pub chunk_listener: Arc<ChunkListener>,
}

/// A running Spawn-stage generation task ([`Level::claim_spawn_stage`]); ends on drop.
pub struct SpawnStageClaim(Arc<AtomicUsize>);

impl Drop for SpawnStageClaim {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct TickData {
    pub block_ticks: Vec<OrderedTick<&'static Block>>,
    pub fluid_ticks: Vec<OrderedTick<&'static Fluid>>,
    pub random_ticks: Vec<RandomTickSample>,
}

#[derive(Clone, Copy)]
pub struct RandomTickSample {
    pub position: BlockPos,
    pub tick_block: bool,
    pub tick_fluid: bool,
}

pub struct LevelFolder {
    pub root_folder: PathBuf,
    pub dim_folder: PathBuf,
    pub region_folder: PathBuf,
    pub entities_folder: PathBuf,
    pub poi_folder: PathBuf,
}

/// The folder of dimension `dimension_name` in the world folder `root_folder`.
///
/// As a level opens it: the 26.2 canonical `dimensions/<namespace>/<name>`, or a pre-26.2
/// legacy folder that already has region files.
#[must_use]
pub fn dimension_folder(root_folder: &Path, dimension_name: &str) -> PathBuf {
    let (namespace, name) = match dimension_name.split_once(':') {
        Some((ns, n)) => (ns, n),
        None => ("minecraft", dimension_name),
    };

    // 26.2 canonical layout: root_folder/dimensions/<namespace>/<name>
    let canonical_dim_folder = root_folder.join("dimensions").join(namespace).join(name);

    // Check if canonical 26.2 folder exists, or fall back to pre-26.2 legacy folders
    if canonical_dim_folder.exists() {
        canonical_dim_folder
    } else if dimension_name == Dimension::OVERWORLD.minecraft_name
        && root_folder.join("region").exists()
    {
        root_folder.to_path_buf()
    } else if dimension_name == Dimension::THE_NETHER.minecraft_name
        && root_folder.join("DIM-1").join("region").exists()
    {
        root_folder.join("DIM-1")
    } else if dimension_name == Dimension::THE_END.minecraft_name
        && root_folder.join("DIM1").join("region").exists()
    {
        root_folder.join("DIM1")
    } else {
        canonical_dim_folder
    }
}

/// Writes entity chunks of a save cut's journal into the entity files of a dimension.
///
/// The dimension is `dimension_name` of the world folder `root_folder` (s12t, region mode: the
/// server was killed while that cut wrote its files). Called at the start, before any level is
/// opened, so it needs no level: also the worlds a plugin creates later are written. Writing the
/// same records twice gives the same files.
///
/// # Errors
/// A chunk could not be written into its file.
pub async fn replay_entity_chunks(
    level_config: &LevelConfig,
    root_folder: &Path,
    dimension_name: &str,
    chunks: Vec<(Vector2<i32>, Vec<pumpkin_nbt::compound::NbtCompound>)>,
) -> Result<(), String> {
    if chunks.is_empty() {
        return Ok(());
    }
    let dim_folder = dimension_folder(root_folder, dimension_name);
    let folder = LevelFolder {
        root_folder: root_folder.to_path_buf(),
        region_folder: dim_folder.join("region"),
        entities_folder: dim_folder.join("entities"),
        poi_folder: dim_folder.join("poi"),
        dim_folder,
    };
    std::fs::create_dir_all(&folder.entities_folder).map_err(|error| {
        format!(
            "cannot create {}: {error}",
            folder.entities_folder.display()
        )
    })?;
    // As a level opens it: files of another format are converted first.
    let unconverted = crate::chunk::io::converter::convert_folder(
        &folder.entities_folder,
        &level_config.chunk,
        true,
    )
    .map_err(|error| {
        format!(
            "cannot convert the entity files in {}: {error}",
            folder.entities_folder.display()
        )
    })?
    .unconverted;
    let saver: EntitySaver = match &level_config.chunk {
        ChunkConfig::Linear => LevelFileIO::Linear(ChunkFileManager::new((), unconverted)),
        ChunkConfig::Anvil(config) => {
            LevelFileIO::Anvil(ChunkFileManager::new(config.clone(), unconverted))
        }
        ChunkConfig::Pump => LevelFileIO::Pump(ChunkFileManager::new((), unconverted)),
    };
    let positions: Vec<_> = chunks.iter().map(|(pos, _)| *pos).collect();
    let chunks = chunks
        .into_iter()
        .map(|(pos, entities)| {
            let chunk = ChunkEntityData::empty(pos.x, pos.y, false);
            *chunk
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = entities;
            chunk.dirty.store(true, Ordering::Relaxed);
            (pos, Arc::new(chunk))
        })
        .collect();
    saver
        .save_chunks(&folder, chunks)
        .await
        .map_err(|error| error.to_string())?;
    saver
        .flush_chunks(&folder, &positions)
        .await
        .map_err(|error| error.to_string())
}

impl Level {
    #[must_use]
    pub fn from_root_folder(
        level_config: &LevelConfig,
        root_folder: PathBuf,
        seed: i64,
        dimension: Dimension,
    ) -> Arc<Self> {
        let settings = read_world_gen_settings(&root_folder);
        let generator = settings
            .as_ref()
            .and_then(|settings| settings.dimensions.get(dimension.minecraft_name))
            .map(|settings| &settings.generator);
        let generate_structures = settings
            .as_ref()
            .is_none_or(|settings| settings.generate_structures);
        Self::from_root_folder_with_generator(
            level_config,
            root_folder,
            seed,
            dimension,
            generator,
            generate_structures,
        )
    }

    /// Opens a level with the generator selected by the caller.
    #[must_use]
    #[expect(clippy::too_many_lines)]
    pub fn from_root_folder_with_generator(
        level_config: &LevelConfig,
        root_folder: PathBuf,
        seed: i64,
        dimension: Dimension,
        generator: Option<&Generator>,
        generate_structures: bool,
    ) -> Arc<Self> {
        let dim_folder = dimension_folder(&root_folder, dimension.minecraft_name);

        let region_folder = dim_folder.join("region");
        let entities_folder = dim_folder.join("entities");
        let poi_folder = dim_folder.join("poi");

        let _ = std::fs::create_dir_all(&region_folder);
        let _ = std::fs::create_dir_all(&entities_folder);
        let _ = std::fs::create_dir_all(&poi_folder);

        let level_folder = Arc::new(LevelFolder {
            root_folder,
            dim_folder,
            region_folder,
            entities_folder,
            poi_folder,
        });

        let mut is_flat = false;
        let mut flat_layers = Vec::new();
        let mut flat_biome = "minecraft:plains".to_string();
        let mut generator_settings_name: Option<String> = None;
        let mut biome_source: Option<crate::world_info::BiomeSource> = None;
        let mut structure_overrides: Option<Vec<String>> = None;

        if let Some(generator) = generator {
            biome_source.clone_from(&generator.biome_source);

            if generator.generator_type == "minecraft:flat" {
                is_flat = true;
                let flat_settings = generator
                    .settings
                    .as_ref()
                    .and_then(crate::world_info::GeneratorSettings::as_flat_settings)
                    .or_else(|| {
                        crate::world_info::FlatLevelGeneratorPreset::from_name("classic_flat")
                            .map(|p| p.settings)
                    });
                if let Some(flat_settings) = flat_settings {
                    flat_layers = flat_settings.to_flat_layers();
                    structure_overrides = flat_settings.structure_overrides_vec();
                    flat_biome = flat_settings.biome;
                }
            } else if let Some(crate::world_info::GeneratorSettings::Reference(s)) =
                &generator.settings
            {
                generator_settings_name = Some(s.clone());
            }
        }
        if !generate_structures {
            structure_overrides = Some(Vec::new());
        }

        let dim_min_y = dimension.min_y;
        let dim_height = dimension.height;
        let seed = Seed(seed as u64);
        let world_gen: Arc<WorldGenerator> = Arc::from(get_world_gen_with_all_settings(
            seed,
            dimension,
            is_flat,
            flat_layers,
            flat_biome,
            generator_settings_name.as_deref(),
            biome_source.as_ref(),
            structure_overrides.as_deref(),
        ));
        if let Some(cache) = world_gen.global_structure_cache() {
            cache.ensure_strongholds_generated();
            // Paper's AsyncStructureSpawnEvent is decided once per start for the world's life.
            cache.persist_spawn_decisions(
                &level_folder
                    .dim_folder
                    .join("data")
                    .join("pumpkin_structure_spawns.txt"),
            );
        }

        let target_format =
            crate::chunk::io::converter::RegionFormat::from_config(&level_config.chunk);
        let convert = |folder: &Path| match crate::chunk::io::converter::convert_folder(
            folder,
            &level_config.chunk,
            true,
        ) {
            Ok(stats) => {
                if stats.regions_converted > 0 {
                    info!(
                        "Converted {} region(s) ({} chunk(s)) in {} to {} format",
                        stats.regions_converted,
                        stats.chunks_converted,
                        folder.display(),
                        target_format.name()
                    );
                }
                stats.unconverted
            }
            Err(err) => {
                error!(
                    "Failed converting region files in {} to {} format: {err}",
                    folder.display(),
                    target_format.name()
                );
                FxHashSet::default()
            }
        };
        let chunks = convert(&level_folder.region_folder);
        let entities = convert(&level_folder.entities_folder);

        let chunk_saver = Arc::new(match &level_config.chunk {
            ChunkConfig::Linear => ChunkSaver::Linear(ChunkFileManager::new((), chunks)),
            ChunkConfig::Anvil(config) => {
                ChunkSaver::Anvil(ChunkFileManager::new(config.clone(), chunks))
            }
            ChunkConfig::Pump => ChunkSaver::Pump(ChunkFileManager::new((), chunks)),
        });
        let entity_saver = Arc::new(match &level_config.chunk {
            ChunkConfig::Linear => EntitySaver::Linear(ChunkFileManager::new((), entities)),
            ChunkConfig::Anvil(config) => {
                EntitySaver::Anvil(ChunkFileManager::new(config.clone(), entities))
            }
            ChunkConfig::Pump => EntitySaver::Pump(ChunkFileManager::new((), entities)),
        });

        let pending_entity_generations = Arc::new(DashMap::new());
        let level_channel = Arc::new(LevelChannel::new());
        let thread_tracker = Mutex::new(Vec::new());
        let listener = Arc::new(ChunkListener::new());
        let rt_handle = OnceLock::new();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let _ = rt_handle.set(handle);
        }

        let level_ref = Arc::new(Self {
            seed,
            world_portal: ArcSwap::new(Arc::new(None)),
            world_gen: ArcSwap::new(world_gen),
            level_folder,
            lighting_config: level_config.lighting,
            light_engine: DynamicLightEngine::new(dim_min_y, dim_min_y + dim_height),
            chunk_saver,
            entity_saver,
            schedule_tick_counts: AtomicU64::new(FIRST_LIVE_TICK_ORDER),
            running_block_ticks: std::sync::Mutex::new(FxHashSet::default()),
            loaded_chunks: Arc::default(),
            loaded_chunk_changes: Arc::new(SegQueue::new()),
            loaded_entity_chunks: Arc::default(),
            unreadable_chunks: dashmap::DashSet::default(),
            save_excluded: dashmap::DashSet::default(),
            any_save_excluded: AtomicBool::new(false),
            chunks_with_scheduled_ticks: Arc::new(dashmap::DashSet::new()),
            chunk_loading: Mutex::new(ChunkLoading::new(level_channel.clone())),
            chunk_watchers: Arc::new(DashMap::new()),
            tasks: TaskTracker::new(),
            rt_handle,
            chunk_system_tasks: TaskTracker::new(),
            cancel_token: CancellationToken::new(),
            shut_down_chunk_system: AtomicBool::new(false),
            spawn_stage_paused: AtomicBool::new(false),
            spawn_stage_in_flight: Arc::new(AtomicUsize::new(0)),
            should_save: AtomicBool::new(false),
            should_unload: AtomicBool::new(false),
            save_enabled: AtomicBool::new(true),
            autosave_ticks: level_config.autosave_ticks,
            pending_entity_generations,
            level_channel: level_channel.clone(),
            thread_tracker,
            chunk_listener: listener.clone(),
        });

        GenerationSchedule::create(
            4,
            level_ref.clone(),
            level_channel,
            listener,
            level_ref
                .thread_tracker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_mut(),
        );

        level_ref
    }

    pub fn set_world_gen(&self, generator: Arc<WorldGenerator>) {
        self.world_gen.store(generator);
    }

    #[must_use]
    pub fn world_gen(&self) -> Arc<WorldGenerator> {
        self.world_gen.load_full()
    }

    pub fn spawn_entity_generation(self: &Arc<Self>, pos: Vector2<i32>) {
        let arc_chunk =
            self.cache_entity_chunk(pos, Arc::new(ChunkEntityData::empty(pos.x, pos.y, false)));

        if let Some((_, waiters)) = self.pending_entity_generations.remove(&pos) {
            for tx in waiters {
                let _ = tx.send(arc_chunk.clone());
            }
        }
    }

    /// Spawns a task associated with this world. All tasks spawned with this method are awaited
    /// when the client. This means tasks should complete in a reasonable (no looping) amount of time.
    pub fn spawn_task<F>(&self, task: F) -> Option<JoinHandle<F::Output>>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        if let Some(handle) = self.rt_handle.get() {
            Some(self.tasks.spawn_on(task, handle))
        } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let _ = self.rt_handle.set(handle.clone());
            Some(self.tasks.spawn_on(task, &handle))
        } else {
            None
        }
    }

    /// Claims a start of a Spawn-stage generation task for the scheduler: `None` once
    /// [`Self::pause_spawn_stage`] was called (the task waits in the queue). The claim lasts
    /// until the worker job that runs the stage ends (the claim moves into it), so
    /// [`Self::pause_spawn_stage`] sees every stage that may still hand out entities.
    pub(crate) fn claim_spawn_stage(&self) -> Option<SpawnStageClaim> {
        // Counted before the flag is read; the pause sets the flag before it reads the count
        // (both `SeqCst`): either this start sees the pause or the pause sees this start.
        self.spawn_stage_in_flight.fetch_add(1, Ordering::SeqCst);
        if self.spawn_stage_paused.load(Ordering::SeqCst) {
            self.spawn_stage_in_flight.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(SpawnStageClaim(self.spawn_stage_in_flight.clone()))
    }

    /// Whether [`Self::pause_spawn_stage`] was called.
    #[must_use]
    pub fn spawn_stage_paused(&self) -> bool {
        self.spawn_stage_paused.load(Ordering::Relaxed)
    }

    /// Stops new Spawn-stage generation tasks for good and waits up to `wait` until those that
    /// run have ended (region mode shutdown, `pumpkin-core` `gen_entities`: after this no
    /// generation thread hands out structure entities or chunk-generation creatures, so a final
    /// save can take every one of them). Other stages go on. Returns whether none runs any more.
    pub async fn pause_spawn_stage(&self, wait: Duration) -> bool {
        self.spawn_stage_paused.store(true, Ordering::SeqCst);
        self.level_channel.notify();
        let deadline = std::time::Instant::now() + wait;
        while self.spawn_stage_in_flight.load(Ordering::SeqCst) != 0 {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        true
    }

    pub async fn shutdown(&self) {
        let world_id = self.level_folder.root_folder.display();
        info!("Saving level ({})...", world_id);
        self.cancel_token.cancel();
        self.shut_down_chunk_system.store(true, Ordering::Relaxed);
        self.level_channel.notify();

        self.tasks.close();
        self.chunk_system_tasks.close();

        let handles = {
            let mut lock = self
                .thread_tracker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lock.drain(..).collect::<Vec<_>>()
        };

        let handle_count = handles.len();
        info!("Joining {} threads for {}...", handle_count, world_id);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let _ = std::thread::Builder::new()
            .name("Thread-Joiner".into())
            .spawn(move || {
                let mut failed_count = 0;
                for handle in handles {
                    if handle.join().is_err() {
                        failed_count += 1;
                    }
                }
                let _ = tx.send(failed_count);
            });

        match timeout(Duration::from_secs(3), rx).await {
            Ok(Ok(failed_count)) => {
                if failed_count > 0 {
                    warn!(
                        "{} threads failed to join properly for {}.",
                        failed_count, world_id
                    );
                }
            }
            Ok(Err(_)) => {
                warn!("Thread join task panicked for {}.", world_id);
            }
            Err(_) => {
                warn!("Timed out waiting for threads to join for {}.", world_id);
            }
        }

        self.tasks.wait().await;
        self.chunk_system_tasks.wait().await;

        // save all chunks currently in memory
        let chunks_to_write = self
            .loaded_entity_chunks
            .iter()
            .map(|chunk| (*chunk.key(), chunk.value().clone()))
            .collect::<Vec<_>>();
        self.loaded_entity_chunks.clear();

        self.write_entity_chunks(chunks_to_write).await;

        info!("Flushing chunk data to disk for {}...", world_id);
        self.chunk_saver.flush_all().await;
        info!("Flushing entity data to disk for {}...", world_id);
        self.entity_saver.flush_all().await;
    }

    /// Writes region files whose saved chunks have waited long enough.
    pub async fn flush_due_regions(&self) {
        self.chunk_saver.flush_due().await;
        self.entity_saver.flush_due().await;
    }

    pub fn loaded_chunk_count(&self) -> usize {
        self.loaded_chunks.len()
    }

    pub fn list_cached(&self) {
        for entry in self.loaded_chunks.iter() {
            debug!("In map: {:?}", entry.key());
        }
    }

    /// Marks chunks as "watched" by a unique player. When no players are watching a chunk,
    /// it is removed from memory. Should only be called on chunks the player was not watching
    /// before
    pub fn mark_chunks_as_newly_watched(&self, chunks: &[Vector2<i32>]) {
        for chunk in chunks {
            self.chunk_watchers
                .entry(*chunk)
                .and_modify(|count| *count = count.saturating_add(1))
                .or_insert(1);
        }
    }

    /// Marks chunks no longer "watched" by a unique player. When no players are watching a chunk,
    /// it is removed from memory. Should only be called on chunks the player was watching before
    pub fn mark_chunks_as_not_watched(
        &self,
        chunks: impl IntoIterator<Item = impl std::borrow::Borrow<Vector2<i32>>>,
    ) -> Vec<Vector2<i32>> {
        let mut chunks_to_clean = Vec::new();

        for chunk in chunks {
            let chunk = chunk.borrow();
            if let Entry::Occupied(mut entry) = self.chunk_watchers.entry(*chunk) {
                *entry.get_mut() = entry.get().saturating_sub(1);
                if *entry.get() == 0 {
                    entry.remove();
                    chunks_to_clean.push(*chunk);
                }
            }
        }

        chunks_to_clean
    }

    /// Returns whether the chunk should be removed from memory
    #[inline]
    pub fn mark_chunk_as_not_watched(&self, chunk: Vector2<i32>) -> bool {
        !self.mark_chunks_as_not_watched([chunk]).is_empty()
    }

    /// Region scope (S7): reports ticket footprint edges of this level to `listener`, starting
    /// with every chunk that has ticket intent now.
    pub fn set_footprint_listener(
        &self,
        listener: Arc<dyn crate::chunk_system::FootprintListener>,
    ) {
        self.chunk_loading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_footprint_listener(listener);
    }

    /// A player watcher or direct loading ticket keeps this chunk's entities in memory.
    pub fn is_chunk_retained(&self, chunk: &Vector2<i32>) -> bool {
        self.chunk_watchers
            .get(chunk)
            .is_some_and(|count| *count != 0)
            || self.has_loading_ticket(*chunk)
    }

    fn has_loading_ticket(&self, chunk: Vector2<i32>) -> bool {
        self.chunk_loading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ticket
            .contains_key(&chunk)
    }

    pub fn clean_entity_chunks(
        self: &Arc<Self>,
        chunks: impl IntoIterator<Item = impl std::borrow::Borrow<Vector2<i32>>>,
    ) {
        let chunks_to_process: Vec<_> = chunks
            .into_iter()
            .filter_map(|pos_borrow| {
                let pos = pos_borrow.borrow();
                let watchers = self.chunk_watchers.entry(*pos);
                if matches!(&watchers, Entry::Occupied(entry) if *entry.get() != 0) {
                    return None;
                }

                let loading = self
                    .chunk_loading
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if loading.ticket.contains_key(pos) {
                    return None;
                }

                self.loaded_entity_chunks
                    .get(pos)
                    .map(|chunk| (*pos, chunk.clone()))
            })
            .collect();

        if chunks_to_process.is_empty() {
            return;
        }

        let level = self.clone();
        self.spawn_task(async move {
            debug!("Writing {} entity chunks to disk", chunks_to_process.len());
            level.write_entity_chunks(chunks_to_process.clone()).await;

            for (pos, saved_chunk) in chunks_to_process {
                let watchers = level.chunk_watchers.entry(pos);
                if matches!(&watchers, Entry::Occupied(entry) if *entry.get() != 0) {
                    continue;
                }

                let loading = level
                    .chunk_loading
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if loading.ticket.contains_key(&pos)
                    || saved_chunk.live.load(Ordering::Acquire)
                    || saved_chunk.is_dirty()
                {
                    continue;
                }

                if let Entry::Occupied(entry) = level.loaded_entity_chunks.entry(pos)
                    && Arc::ptr_eq(entry.get(), &saved_chunk)
                {
                    entry.remove();
                }
            }
        });
    }

    pub fn get_tick_data(
        &self,
        active_chunks: &FxHashSet<Vector2<i32>>,
        random_tick_speed: i64,
    ) -> TickData {
        self.get_tick_data_with(active_chunks, random_tick_speed, |_| {})
    }

    /// [`Self::get_tick_data`] that reports every chunk whose scheduled ticks it steps (the
    /// region debug check `step_tick_once`).
    pub fn get_tick_data_with(
        &self,
        active_chunks: &FxHashSet<Vector2<i32>>,
        random_tick_speed: i64,
        on_step: impl FnMut(Vector2<i32>),
    ) -> TickData {
        self.get_tick_data_in(
            active_chunks,
            &FxHashSet::default(),
            random_tick_speed,
            on_step,
        )
    }

    /// [`Self::get_tick_data_with`] where the `block_ticking` chunks also run their scheduled
    /// block and fluid ticks, but no random ticks (vanilla block-ticking chunks that are not
    /// entity ticking).
    pub fn get_tick_data_in(
        &self,
        active_chunks: &FxHashSet<Vector2<i32>>,
        block_ticking: &FxHashSet<Vector2<i32>>,
        random_tick_speed: i64,
        mut on_step: impl FnMut(Vector2<i32>),
    ) -> TickData {
        let samples_per_section = random_tick_speed.max(0);

        let mut ticks = TickData {
            block_ticks: Vec::new(),
            fluid_ticks: Vec::new(),
            random_ticks: Vec::with_capacity(active_chunks.len() * 3),
        };

        // 1. Process active chunks (random ticks, block entities)
        for pos in active_chunks {
            if let Some(chunk) = self.loaded_chunks.get(pos) {
                let chunk = chunk.value();
                let chunk_x_base = chunk.x * 16;
                let chunk_z_base = chunk.z * 16;
                let section_count = chunk.section.count;

                // Use the bitmask to skip sections
                let mask = chunk.section.randomly_ticking_mask.load(Ordering::Relaxed);
                if mask != 0 {
                    let sections = chunk
                        .section
                        .block_sections
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let min_y = chunk.section.min_y;

                    for i in 0..section_count {
                        if (mask & (1 << i)) == 0 {
                            continue;
                        }
                        let y_base = min_y + (i as i32 * 16);
                        for _ in 0..samples_per_section {
                            let r = rand::random::<u32>();
                            let x_offset = (r & 0xF) as usize;
                            let z_offset = (r >> 8 & 0xF) as usize;
                            let y_in_section = ((r >> 4) & 0xF) as usize;

                            let block_state_id = sections[i].get(x_offset, y_in_section, z_offset);
                            let tick_block = has_random_ticks(block_state_id);
                            let tick_fluid = has_random_ticking_fluid(block_state_id);
                            if tick_block || tick_fluid {
                                ticks.random_ticks.push(RandomTickSample {
                                    position: BlockPos::new(
                                        chunk_x_base + x_offset as i32,
                                        y_base + y_in_section as i32,
                                        chunk_z_base + z_offset as i32,
                                    ),
                                    tick_block,
                                    tick_fluid,
                                });
                            }
                        }
                    }
                }
            }
        }

        // 2. Process chunks with scheduled ticks
        // We collect keys first to avoid holding DashSet shard lock while accessing loaded_chunks (deadlock risk)
        let scheduled_chunk_pos: Vec<_> = self
            .chunks_with_scheduled_ticks
            .iter()
            .map(|p| *p)
            .collect();
        for pos in scheduled_chunk_pos {
            if self.loaded_chunks.contains_key(&pos)
                && !active_chunks.contains(&pos)
                && !block_ticking.contains(&pos)
            {
                continue;
            }
            if let Some(chunk) = self.loaded_chunks.get(&pos) {
                let chunk = chunk.value();
                on_step(pos);
                ticks.block_ticks.append(&mut chunk.block_ticks.step_tick());
                ticks.fluid_ticks.append(&mut chunk.fluid_ticks.step_tick());

                // Remove from set if it no longer has ticks
                if !chunk.block_ticks.has_ticks() && !chunk.fluid_ticks.has_ticks() {
                    self.chunks_with_scheduled_ticks.remove(&pos);
                }
            } else {
                self.chunks_with_scheduled_ticks.remove(&pos); // Chunk unloaded
            }
        }

        ticks.block_ticks.sort_unstable();
        ticks.fluid_ticks.sort_unstable();

        ticks
    }

    pub fn clean_entity_chunk(self: &Arc<Self>, chunk: &Vector2<i32>) {
        self.clean_entity_chunks([*chunk]);
    }

    pub fn is_chunk_watched(&self, chunk: &Vector2<i32>) -> bool {
        self.chunk_watchers.get(chunk).is_some()
    }

    pub fn clean_memory(self: &Arc<Self>) -> Vec<Vector2<i32>> {
        self.chunk_watchers.retain(|_, watcher| *watcher != 0);
        let ticketed: FxHashSet<_> = self
            .chunk_loading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ticket
            .keys()
            .copied()
            .collect();

        // The eviction task locks watchers before entity chunks.
        let mut entity_chunks_to_remove: Vec<_> = self
            .loaded_entity_chunks
            .iter()
            .map(|entry| *entry.key())
            .collect();
        entity_chunks_to_remove
            .retain(|pos| !self.chunk_watchers.contains_key(pos) && !ticketed.contains(pos));

        // We do not clean them here because we want the caller to save any active entities in them first.

        // if the difference is too big, we can shrink the loaded chunks
        // (1024 chunks is the equivalent to a 32x32 chunks area)
        if self.chunk_watchers.capacity() - self.chunk_watchers.len() >= 4096 {
            self.chunk_watchers.shrink_to_fit();
        }

        if self.loaded_chunks.capacity() - self.loaded_chunks.len() >= 4096 {
            self.loaded_chunks.shrink_to_fit();
        }

        if self.loaded_entity_chunks.capacity() - self.loaded_entity_chunks.len() >= 4096 {
            self.loaded_entity_chunks.shrink_to_fit();
        }
        entity_chunks_to_remove
    }

    pub async fn get_or_fetch_chunk<R, F: Fn(&SyncChunk) -> R>(
        self: &Arc<Self>,
        pos: Vector2<i32>,
        f: F,
    ) -> R {
        // Check if already in memory
        if let Some(res) = self.read_chunk_sync(&pos, &f) {
            return res;
        }
        let chunk = self.fetch_chunk(pos).await;
        let fresh = self.loaded_chunks.insert(pos, chunk.clone()).is_none();
        // After the insert, like `GenerationSchedule::publish_chunk`: a sleeper that sees the new
        // stamp also finds the chunk.
        pumpkin_util::lith::stamps::bump_chunk(pos.x, pos.y);
        if fresh {
            self.loaded_chunk_changes
                .push(LoadedChunkChange::Loaded(pos));
        }
        f(&chunk)
    }

    /// Returns whether the chunk at `pos` is currently loaded in memory or exists on disk.
    pub async fn is_chunk_generated(&self, pos: Vector2<i32>) -> bool {
        if self.is_chunk_loaded(&pos) {
            return true;
        }
        self.chunk_saver
            .is_chunk_generated(&self.level_folder, pos)
            .await
    }

    /// Deletes an unloaded chunk (and its entity chunk) from disk storage.
    /// Returns `false` if the chunk is currently loaded or did not exist on disk.
    pub async fn delete_chunk(&self, pos: Vector2<i32>) -> bool {
        if self.is_chunk_loaded(&pos) {
            return false;
        }
        let chunk_deleted = self.chunk_saver.delete_chunk(&self.level_folder, pos).await;
        let entity_deleted = self
            .entity_saver
            .delete_chunk(&self.level_folder, pos)
            .await;
        chunk_deleted || entity_deleted
    }

    pub fn loaded_chunk_changes(&self) -> impl Iterator<Item = LoadedChunkChange> + '_ {
        std::iter::from_fn(|| self.loaded_chunk_changes.pop())
    }

    /// Lets the ticks that were saved with a loaded chunk run.
    pub fn resume_scheduled_ticks(&self, pos: Vector2<i32>) {
        if self.read_chunk_sync(&pos, |chunk| {
            chunk.block_ticks.has_ticks() || chunk.fluid_ticks.has_ticks()
        }) == Some(true)
        {
            self.chunks_with_scheduled_ticks.insert(pos);
        }
    }

    async fn fetch_chunk(self: &Arc<Self>, pos: Vector2<i32>) -> SyncChunk {
        let recv = self.chunk_listener.add_single_chunk_listener(pos);

        {
            let mut lock = self
                .chunk_loading
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lock.add_force_ticket(pos);
            lock.send_change();
        };

        let chunk = recv
            .await
            .unwrap_or_else(|_| ChunkData::empty_sync(pos.x, pos.y));

        {
            let mut lock = self
                .chunk_loading
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lock.remove_force_ticket(pos);
            lock.send_change();
        };

        chunk
    }

    async fn load_single_entity_chunk(
        &self,
        pos: Vector2<i32>,
    ) -> Result<(SyncEntityChunk, bool), ChunkReadingError> {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        self.entity_saver
            .fetch_chunks(&self.level_folder, &[pos], tx)
            .await;

        match rx.recv().await {
            Some(LoadedData::Loaded(chunk)) => Ok((chunk, false)),
            Some(LoadedData::Error((_, err))) => Err(err),
            Some(LoadedData::Missing(_)) => Err(ChunkReadingError::ChunkNotExist),
            None => Err(ChunkReadingError::IoError(std::io::Error::other(
                "the region reader gave no answer",
            ))),
        }
    }

    fn cache_entity_chunk(&self, pos: Vector2<i32>, chunk: SyncEntityChunk) -> SyncEntityChunk {
        self.loaded_entity_chunks
            .entry(pos)
            .or_insert(chunk)
            .clone()
    }

    /// Stands in for an entity chunk that could not be read, leaving the stored one alone.
    fn cache_unreadable_entity_chunk(
        &self,
        pos: Vector2<i32>,
        err: &ChunkReadingError,
    ) -> SyncEntityChunk {
        error!(
            "Failed to read entity chunk {} {} in {}: {err}. The stored data is left as it is; entities in this chunk will not be saved",
            pos.x,
            pos.y,
            self.level_folder.entities_folder.display()
        );
        self.cache_entity_chunk(pos, Arc::new(ChunkEntityData::empty(pos.x, pos.y, true)))
    }

    pub fn receive_entity_chunks(
        self: &Arc<Self>,
        chunks: Vec<Vector2<i32>>,
    ) -> Receiver<(Weak<ChunkEntityData>, bool)> {
        let (sender, receiver) = mpsc::channel(64);
        let level = self.clone();

        self.spawn_task(async move {
            let cancel_notifier = level.cancel_token.cancelled();

            let fetch_task = async {
                let to_fetch: Vec<_> = chunks
                    .iter()
                    .filter(|pos| {
                        level.loaded_entity_chunks.get(pos).is_none_or(|chunk| {
                            let _ = sender.try_send((Arc::downgrade(chunk.value()), false));
                            false // Don't fetch
                        })
                    })
                    .copied()
                    .collect();

                if !to_fetch.is_empty() {
                    let (tx, mut rx) = tokio::sync::mpsc::channel::<
                        LoadedData<SyncEntityChunk, ChunkReadingError>,
                    >(to_fetch.len());

                    level
                        .entity_saver
                        .fetch_chunks(&level.level_folder, &to_fetch, tx)
                        .await;

                    while let Some(data) = rx.recv().await {
                        match data {
                            LoadedData::Loaded(chunk) => {
                                let pos = Vector2::new(chunk.x, chunk.z);
                                let chunk = level.cache_entity_chunk(pos, chunk);
                                let _ = sender.send((Arc::downgrade(&chunk), true)).await;
                            }
                            LoadedData::Error((pos, err)) => {
                                let chunk = level.cache_unreadable_entity_chunk(pos, &err);
                                let _ = sender.send((Arc::downgrade(&chunk), true)).await;
                            }
                            LoadedData::Missing(pos) => {
                                let (tx, rx) = oneshot::channel();
                                match level.pending_entity_generations.entry(pos) {
                                    dashmap::mapref::entry::Entry::Occupied(mut entry) => {
                                        entry.get_mut().push(tx);
                                    }
                                    dashmap::mapref::entry::Entry::Vacant(entry) => {
                                        entry.insert(vec![tx]);
                                        level.spawn_entity_generation(pos);
                                    }
                                }
                                let sender_clone = sender.clone();
                                level.spawn_task(async move {
                                    if let Ok(chunk) = rx.await {
                                        let _ =
                                            sender_clone.send((Arc::downgrade(&chunk), true)).await;
                                    }
                                });
                            }
                        }
                    }
                }
            };

            select! {
                () = cancel_notifier => {},
                () = fetch_task => {}
            }
        });

        receiver
    }

    pub async fn get_entity_chunk(self: &Arc<Self>, pos: Vector2<i32>) -> SyncEntityChunk {
        if let Some(chunk) = self.loaded_entity_chunks.get(&pos) {
            return chunk.clone();
        }

        match self.load_single_entity_chunk(pos).await {
            Ok((chunk, _)) => self.cache_entity_chunk(pos, chunk),
            Err(ChunkReadingError::ChunkNotExist) => {
                let (tx, rx) = oneshot::channel();
                match self.pending_entity_generations.entry(pos) {
                    dashmap::mapref::entry::Entry::Occupied(mut entry) => {
                        entry.get_mut().push(tx);
                    }
                    dashmap::mapref::entry::Entry::Vacant(entry) => {
                        entry.insert(vec![tx]);
                        self.spawn_entity_generation(pos);
                    }
                }
                rx.await.unwrap_or_else(|_| {
                    self.cache_entity_chunk(
                        pos,
                        Arc::new(ChunkEntityData::empty(pos.x, pos.y, false)),
                    )
                })
            }
            Err(err) => self.cache_unreadable_entity_chunk(pos, &err),
        }
    }

    pub fn get_block_state(&self, position: &BlockPos) -> BlockStateId {
        let (chunk_coordinate, relative) = position.chunk_and_chunk_relative_position();
        let id = self
            .read_chunk_sync(&chunk_coordinate, |chunk| {
                chunk.section.get_block_absolute_y(
                    relative.x as usize,
                    relative.y,
                    relative.z as usize,
                )
            })
            .flatten();

        id.unwrap_or(Block::VOID_AIR.default_state.id)
    }

    pub fn set_block_state(
        &self,
        position: &BlockPos,
        block_state_id: BlockStateId,
    ) -> BlockStateId {
        let (chunk_coordinate, relative) = position.chunk_and_chunk_relative_position();
        self.read_chunk_sync(&chunk_coordinate, |chunk| {
            let replaced_block_state_id = chunk.set_block_absolute_y(
                relative.x as usize,
                relative.y,
                relative.z as usize,
                block_state_id,
            );
            if replaced_block_state_id != block_state_id {
                chunk.mark_dirty(true);
            }
            replaced_block_state_id
        })
        .unwrap_or(Block::VOID_AIR.default_state.id)
    }

    pub async fn write_chunks(&self, chunks_to_write: Vec<(Vector2<i32>, SyncChunk)>) {
        if chunks_to_write.is_empty() {
            return;
        }

        let chunk_saver = self.chunk_saver.clone();
        let level_folder = self.level_folder.clone();

        trace!("Sending chunks to ChunkIO {:}", chunks_to_write.len());
        if let Err(error) = chunk_saver
            .save_chunks(&level_folder, chunks_to_write)
            .await
        {
            error!("Failed writing Chunk to disk {error}");
        }
    }

    pub async fn write_entity_chunks(&self, chunks_to_write: Vec<(Vector2<i32>, SyncEntityChunk)>) {
        if chunks_to_write.is_empty() {
            return;
        }

        let chunk_saver = self.entity_saver.clone();
        let level_folder = self.level_folder.clone();

        trace!("Sending chunks to ChunkIO {:}", chunks_to_write.len());
        if let Err(error) = chunk_saver
            .save_chunks(&level_folder, chunks_to_write)
            .await
        {
            error!("Failed writing Chunk to disk {error}");
        }
    }

    /// [`Self::write_entity_chunks`] for a save cut (s12t review fix): a failure is returned,
    /// and a format that keeps saved chunks staged (Linear) writes the regions of `chunks` into
    /// their files before this returns, so the cut's journal can be deleted after it.
    ///
    /// # Errors
    /// A chunk could not be written into its file.
    pub async fn write_entity_chunks_durably(
        &self,
        chunks: Vec<(Vector2<i32>, SyncEntityChunk)>,
    ) -> Result<(), String> {
        if chunks.is_empty() {
            return Ok(());
        }
        let positions: Vec<_> = chunks.iter().map(|(pos, _)| *pos).collect();
        let result = self
            .entity_saver
            .save_chunks(&self.level_folder, chunks)
            .await
            .map_err(|error| error.to_string());
        // Also after a failure: the chunks that were saved reach their files.
        let flushed = self
            .entity_saver
            .flush_chunks(&self.level_folder, &positions)
            .await
            .map_err(|error| error.to_string());
        result.and(flushed)
    }

    pub fn is_chunk_loaded(&self, coordinates: &Vector2<i32>) -> bool {
        self.loaded_chunks.contains_key(coordinates)
    }

    /// Takes Paper's `needsDecoration` flag of the loaded chunk at `coordinates`: true
    /// once, for a chunk that became full during this load, false afterwards. The map
    /// guard is released before this returns, so callers may fire events right after.
    pub fn take_new_chunk(&self, coordinates: &Vector2<i32>) -> bool {
        self.loaded_chunks
            .get(coordinates)
            .is_some_and(|chunk| chunk.needs_decoration.swap(false, Ordering::AcqRel))
    }

    /// Whether the chunk is only a generated stand-in, because its stored data could not be
    /// read. Nothing done to it is saved.
    pub fn is_chunk_unreadable(&self, coordinates: &Vector2<i32>) -> bool {
        self.unreadable_chunks.contains(coordinates)
    }

    /// Leaves `chunks` out of every later save of their block data (region mode, S12: the
    /// chunks of a region whose tick did not end at shutdown, FINAL §3.12 step 2). Their stored
    /// data stays the last save; what is in memory may be from the middle of a tick.
    pub fn exclude_chunks_from_save(&self, chunks: impl IntoIterator<Item = Vector2<i32>>) {
        for chunk in chunks {
            self.save_excluded.insert(chunk);
        }
        self.any_save_excluded
            .store(!self.save_excluded.is_empty(), Ordering::Release);
    }

    /// Whether the block data of `coordinates` is never saved again
    /// ([`Self::exclude_chunks_from_save`]).
    #[inline]
    pub fn is_chunk_save_excluded(&self, coordinates: &Vector2<i32>) -> bool {
        self.any_save_excluded.load(Ordering::Acquire) && self.save_excluded.contains(coordinates)
    }

    pub fn read_chunk_sync<R, F: Fn(&SyncChunk) -> R>(
        &self,
        coordinates: &Vector2<i32>,
        f: F,
    ) -> Option<R> {
        self.loaded_chunks.get(coordinates).map(|x| f(x.value()))
    }

    pub fn read_entity_chunk_sync<R, F: Fn(&SyncEntityChunk) -> R>(
        &self,
        coordinates: &Vector2<i32>,
        f: F,
    ) -> Option<R> {
        self.loaded_entity_chunks
            .get(coordinates)
            .map(|x| f(x.value()))
    }

    pub fn get_rough_biome(&self, position: &BlockPos) -> &'static Biome {
        let (chunk_coordinate, relative) = position.chunk_and_chunk_relative_position();
        let id = self.read_chunk_sync(&chunk_coordinate, |chunk| {
            chunk.section.get_rough_biome_absolute_y(
                relative.x as usize,
                relative.y,
                relative.z as usize,
            )
        });
        Biome::from_id(id.flatten().unwrap_or(0)).unwrap_or(&Biome::THE_VOID)
    }

    pub fn with_structure_spawn_bounds<R>(
        &self,
        position: &BlockPos,
        f: impl FnOnce(&[crate::chunk::ChunkStructureBounds]) -> R,
    ) -> Option<R> {
        let chunk_pos = position.chunk_position();
        let chunk = self.loaded_chunks.get(&chunk_pos)?.value().clone();
        let bounds = chunk.structure_spawn_bounds.get_or_init(|| {
            let world_gen = self.world_gen.load();
            let crate::generation::generator::WorldGenerator::Noise(noise_gen) = &**world_gen
            else {
                return Box::new([]);
            };
            let references = crate::ProtoChunk::structure_references_in_chunk(
                noise_gen,
                chunk.x,
                chunk.z,
                chunk.section.min_y,
                (chunk.section.count * crate::chunk::palette::BlockPalette::SIZE) as u16,
                |key| {
                    !pumpkin_data::structures::Structure::get(&key)
                        .spawn_overrides
                        .is_empty()
                },
                None,
            );
            crate::chunk::ChunkStructureBounds::from_collectors(
                chunk.x,
                chunk.z,
                references.iter().map(|(k, col)| (*k, col.as_ref())),
            )
        });
        Some(f(bounds))
    }

    /// Recomputes all structures reaching into `chunk_pos` from the noise generator without
    /// loading unloaded chunks or touching the spawn-bounds cache.
    #[must_use]
    pub fn structures_in_chunk(&self, chunk_pos: Vector2<i32>) -> Option<Vec<ChunkStructureInfo>> {
        let chunk = self.loaded_chunks.get(&chunk_pos)?.value().clone();
        let world_gen = self.world_gen.load();
        let crate::generation::generator::WorldGenerator::Noise(noise_gen) = &**world_gen else {
            return Some(Vec::new());
        };
        let height = u16::try_from(chunk.section.count * crate::chunk::palette::BlockPalette::SIZE)
            .unwrap_or(u16::MAX);
        let references = crate::ProtoChunk::structure_references_with_starts_in_chunk(
            noise_gen,
            chunk.x,
            chunk.z,
            chunk.section.min_y,
            height,
            |_| true,
            None,
        );
        let mut result = Vec::with_capacity(references.len());
        for (structure, start_chunk, collector) in references {
            let mut guard = collector
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.pieces.is_empty() {
                continue;
            }
            let bounding_box = guard.get_adjusted_bounding_box(&structure);
            if result.iter().any(|existing: &ChunkStructureInfo| {
                existing.structure == structure && existing.bounding_box == bounding_box
            }) {
                continue;
            }
            let pieces = guard
                .pieces
                .iter()
                .map(|piece| piece.bounding_box())
                .collect();
            result.push(ChunkStructureInfo {
                structure,
                start_chunk: Some(start_chunk),
                bounding_box,
                pieces,
            });
        }
        Some(result)
    }

    pub fn get_entity_chunk_sync(&self, pos: &Vector2<i32>) -> Option<SyncEntityChunk> {
        self.loaded_entity_chunks
            .get(pos)
            .map(|x| x.value().clone())
    }

    #[must_use]
    pub fn live_entity_chunk_positions(&self) -> Vec<Vector2<i32>> {
        self.loaded_entity_chunks
            .iter()
            .filter(|entry| entry.value().live.load(Ordering::Relaxed))
            .map(|entry| *entry.key())
            .collect()
    }

    pub async fn get_or_fetch_entity_chunk<R, F: Fn(&SyncEntityChunk) -> R>(
        self: &Arc<Self>,
        pos: Vector2<i32>,
        f: F,
    ) -> R {
        if let Some(res) = self.read_entity_chunk_sync(&pos, &f) {
            return res;
        }
        let chunk = self.get_entity_chunk(pos).await;
        f(&chunk)
    }

    pub fn try_get_entity_chunk(
        &self,
        coordinates: Vector2<i32>,
    ) -> Option<dashmap::mapref::one::Ref<'_, Vector2<i32>, Arc<ChunkEntityData>>> {
        self.loaded_entity_chunks.try_get(&coordinates).try_unwrap()
    }

    /// The next order in the world's sequential order: the turn of the entity ticking on this
    /// thread (parallel islands) or of the player whose turn runs here, else a new order after all
    /// others.
    pub fn next_sequential_order(&self) -> u64 {
        order::next_section_order()
            .unwrap_or_else(|| self.schedule_tick_counts.fetch_add(1, Ordering::Relaxed))
    }

    /// Reserves tick orders for `entities` entities; entity `i` starts at
    /// `first + i * ORDERS_PER_ENTITY`.
    pub fn reserve_entity_tick_orders(&self, entities: usize) -> u64 {
        self.schedule_tick_counts.fetch_add(
            entities as u64 * order::ORDERS_PER_ENTITY,
            Ordering::Relaxed,
        )
    }

    pub fn schedule_block_tick(
        &self,
        block: &Block,
        block_pos: BlockPos,
        delay: impl Into<i32>,
        priority: TickPriority,
    ) {
        let tick_order = order::next_entity_order()
            .unwrap_or_else(|| self.schedule_tick_counts.fetch_add(1, Ordering::Relaxed));
        let scheduled_tick = ScheduledTick {
            delay: delay.into(),
            position: block_pos,
            priority,
            // SAFETY: `block` is a valid reference that outlives this function call for scheduling.
            value: unsafe { &*std::ptr::from_ref::<Block>(block) },
        };

        let chunk_pos = block_pos.chunk_position();
        if self
            .read_chunk_sync(&chunk_pos, |chunk| {
                chunk.block_ticks.schedule_tick(&scheduled_tick, tick_order);
            })
            .is_some()
        {
            self.chunks_with_scheduled_ticks.insert(chunk_pos);
        }
    }

    pub fn schedule_fluid_tick(
        &self,
        fluid: &'static Fluid,
        block_pos: BlockPos,
        delay: impl Into<i32>,
        priority: TickPriority,
    ) {
        let tick_order = order::next_entity_order()
            .unwrap_or_else(|| self.schedule_tick_counts.fetch_add(1, Ordering::Relaxed));
        let scheduled_tick = ScheduledTick {
            delay: delay.into(),
            position: block_pos,
            priority,
            value: fluid,
        };

        let chunk_pos = block_pos.chunk_position();
        if self
            .read_chunk_sync(&chunk_pos, |chunk| {
                chunk.fluid_ticks.schedule_tick(&scheduled_tick, tick_order);
            })
            .is_some()
        {
            self.chunks_with_scheduled_ticks.insert(chunk_pos);
        }
    }

    pub fn is_block_tick_scheduled(&self, block_pos: &BlockPos, block: &Block) -> bool {
        self.read_chunk_sync(&block_pos.chunk_position(), |chunk| {
            chunk.block_ticks.is_scheduled(*block_pos, block)
        })
        .unwrap_or(false)
    }

    /// The block ticks that run next, for [`Self::will_block_tick_this_tick`].
    pub fn set_running_block_ticks(&self, ticks: &[OrderedTick<&'static Block>]) {
        let mut running = self
            .running_block_ticks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        running.clear();
        running.extend(ticks.iter().map(|tick| (tick.position, tick.value.id)));
    }

    /// [`Self::set_running_block_ticks`] for one part of the world: drops only the old entries
    /// in the `owned` chunks, so ticks running elsewhere stay.
    ///
    /// No lock other than `running_block_ticks` is taken inside, and no caller code runs while
    /// it is held: `owned` is a plain set (a region's chunk set), not a callback, so lock order
    /// cannot invert against the owner map or the regionizer.
    ///
    /// Note for S6: this scans every running tick of the world under one mutex, once per region
    /// per tick. Per-region running sets would make it O(own ticks).
    pub fn set_running_block_ticks_scoped(
        &self,
        ticks: &[OrderedTick<&'static Block>],
        owned: &FxHashSet<Vector2<i32>>,
    ) {
        let mut running = self
            .running_block_ticks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        replace_owned_running_ticks(
            &mut running,
            owned,
            ticks.iter().map(|tick| (tick.position, tick.value.id)),
        );
    }

    pub fn finish_block_tick(&self, block_pos: &BlockPos, block: &Block) {
        self.running_block_ticks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(*block_pos, block.id));
    }

    /// Vanilla `LevelTicks.willTickThisTick`: the tick was taken from the queue for this tick
    /// and still waits for its turn.
    pub fn will_block_tick_this_tick(&self, block_pos: &BlockPos, block: &Block) -> bool {
        self.running_block_ticks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&(*block_pos, block.id))
    }

    pub fn is_fluid_tick_scheduled(&self, block_pos: &BlockPos, fluid: &Fluid) -> bool {
        self.read_chunk_sync(&block_pos.chunk_position(), |chunk| {
            chunk.fluid_ticks.is_scheduled(*block_pos, fluid)
        })
        .unwrap_or(false)
    }
}

/// Drops the entries of `running` in `owned` chunks, then adds `new`. Entries in other chunks
/// stay.
fn replace_owned_running_ticks(
    running: &mut FxHashSet<(BlockPos, pumpkin_data::BlockId)>,
    owned: &FxHashSet<Vector2<i32>>,
    new: impl IntoIterator<Item = (BlockPos, pumpkin_data::BlockId)>,
) {
    running.retain(|(pos, _)| !owned.contains(&pos.chunk_position()));
    running.extend(new);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::{format::pump::PumpFile, io::RegionFile};

    #[test]
    fn scoped_running_ticks_keep_other_chunks() {
        let stone = Block::STONE.id;
        let dirt = Block::DIRT.id;
        let mine = BlockPos::new(1, 64, 1); // chunk (0, 0)
        let mine_new = BlockPos::new(2, 64, 2); // chunk (0, 0)
        let other = BlockPos::new(17, 64, 1); // chunk (1, 0)
        let mut running: FxHashSet<_> = [(mine, stone), (other, dirt)].into_iter().collect();
        let owned: FxHashSet<_> = std::iter::once(Vector2::new(0, 0)).collect();
        replace_owned_running_ticks(&mut running, &owned, [(mine_new, dirt)]);
        let expected: FxHashSet<_> = [(other, dirt), (mine_new, dirt)].into_iter().collect();
        assert_eq!(running, expected);
    }
    use pumpkin_config::world::LevelConfig;
    use pumpkin_nbt::compound::NbtCompound;
    use tempfile::TempDir;

    #[tokio::test]
    async fn cleaning_entity_chunk_keeps_it_cached_until_saved() {
        let folder = TempDir::new().unwrap();
        let level = Level::from_root_folder(
            &LevelConfig::default(),
            folder.path().to_path_buf(),
            0,
            Dimension::OVERWORLD,
        );
        let pos = Vector2::new(0, 0);
        level.spawn_entity_generation(pos);
        let chunk = level.get_entity_chunk(pos).await;
        chunk.data.lock().unwrap().push(NbtCompound::new());
        chunk.mark_dirty(true);

        level.clean_entity_chunks([pos]);
        let cached = level.get_entity_chunk_sync(&pos).unwrap();
        assert!(Arc::ptr_eq(&chunk, &cached));

        level.shutdown().await;
        let reopened = Level::from_root_folder(
            &LevelConfig::default(),
            folder.path().to_path_buf(),
            0,
            Dimension::OVERWORLD,
        );
        let saved = reopened.get_entity_chunk(pos).await;
        assert_eq!(saved.data.lock().unwrap().len(), 1);
        reopened.shutdown().await;
    }

    #[tokio::test]
    async fn generating_entity_chunk_twice_keeps_existing_records() {
        let folder = TempDir::new().unwrap();
        let level = Level::from_root_folder(
            &LevelConfig::default(),
            folder.path().to_path_buf(),
            0,
            Dimension::OVERWORLD,
        );
        let pos = Vector2::new(0, 0);

        level.spawn_entity_generation(pos);
        let first = level.get_entity_chunk(pos).await;
        first.data.lock().unwrap().push(NbtCompound::new());
        first.mark_dirty(true);

        level.spawn_entity_generation(pos);
        let cached = level.get_entity_chunk(pos).await;
        assert!(Arc::ptr_eq(&first, &cached));
        assert_eq!(cached.data.lock().unwrap().len(), 1);
    }

    /// A level whose missing chunks are air, so loading them takes no real generation.
    fn air_level(root: &std::path::Path) -> Arc<Level> {
        let level = Level::from_root_folder(
            &LevelConfig::default(),
            root.to_path_buf(),
            0,
            Dimension::OVERWORLD,
        );
        level.set_world_gen(Arc::from(crate::generation::get_world_gen(
            Seed(0),
            Dimension::OVERWORLD,
            true,
            Vec::new(),
            "minecraft:plains".to_string(),
        )));
        level.world_portal.store(Arc::new(Some(Arc::new(
            crate::chunk_system::generation::tests::BlockRegistry,
        ))));
        level
    }

    /// Flips the bytes of the stored chunk 0,0 in place. Calling it twice repairs the chunk.
    fn flip_stored_chunk(path: &std::path::Path) -> Vec<u8> {
        let region = PumpFile::open(path, Vector2::new(0, 0)).unwrap();
        let record = region.read_chunk(0).unwrap().unwrap();
        drop(region);
        let mut file = std::fs::read(path).unwrap();
        let start = file
            .windows(record.len())
            .position(|window| window == record)
            .unwrap();
        for byte in &mut file[start..start + record.len()] {
            *byte ^= 0xFF;
        }
        std::fs::write(path, &file).unwrap();
        file[start..start + record.len()].to_vec()
    }

    #[tokio::test]
    async fn unreadable_chunks_are_never_overwritten() {
        let folder = TempDir::new().unwrap();
        let pos = Vector2::new(0, 0);
        let gold_pos = BlockPos::new(8, 100, 8);
        let gold = Block::GOLD_BLOCK.default_state.id;

        let level = air_level(folder.path());
        let chunk = ChunkData::empty_sync(pos.x, pos.y);
        chunk.set_block_absolute_y(8, 100, 8, gold);
        chunk.light_populated.store(true, Ordering::Relaxed);
        chunk.mark_dirty(true);
        level.write_chunks(vec![(pos, chunk)]).await;
        let entities = level.get_entity_chunk(pos).await;
        entities.data.lock().unwrap().push(NbtCompound::new());
        entities.mark_dirty(true);
        level.shutdown().await;

        let name = PumpFile::file_name(pos);
        let files = [
            level.level_folder.region_folder.join(&name),
            level.level_folder.entities_folder.join(&name),
        ];
        let damaged = files.clone().map(|file| flip_stored_chunk(&file));

        let level = air_level(folder.path());
        level.get_or_fetch_chunk(pos, |_| ()).await;
        assert!(level.is_chunk_unreadable(&pos));
        assert!(!level.is_chunk_unreadable(&Vector2::new(1, 0)));
        assert_ne!(level.get_block_state(&gold_pos), gold);
        level.set_block_state(&gold_pos, Block::DIRT.default_state.id);
        let entities = level.get_entity_chunk(pos).await;
        assert!(entities.data.lock().unwrap().is_empty());
        entities.mark_dirty(true);
        level.shutdown().await;

        for (file, damaged) in files.iter().zip(damaged) {
            let region = PumpFile::open(file, pos).unwrap();
            assert_eq!(region.read_chunk(0).unwrap().unwrap(), damaged);
            drop(region);
            flip_stored_chunk(file);
        }

        let level = air_level(folder.path());
        level.get_or_fetch_chunk(pos, |_| ()).await;
        assert!(!level.is_chunk_unreadable(&pos));
        assert_eq!(level.get_block_state(&gold_pos), gold);
        let entities = level.get_entity_chunk(pos).await;
        assert_eq!(entities.data.lock().unwrap().len(), 1);
        level.shutdown().await;
    }

    /// S12: a chunk excluded from saves (its region hung at shutdown) keeps its stored block
    /// data, while the other chunks are saved as usual.
    #[tokio::test]
    async fn chunks_excluded_from_saves_keep_their_stored_data() {
        let folder = TempDir::new().unwrap();
        let (kept, saved) = (Vector2::new(0, 0), Vector2::new(1, 0));
        let gold = Block::GOLD_BLOCK.default_state.id;
        let dirt = Block::DIRT.default_state.id;
        let at = |pos: Vector2<i32>| BlockPos::new(pos.x * 16 + 8, 100, pos.y * 16 + 8);

        let level = air_level(folder.path());
        let chunks = [kept, saved].map(|pos| {
            let chunk = ChunkData::empty_sync(pos.x, pos.y);
            chunk.set_block_absolute_y(8, 100, 8, gold);
            chunk.light_populated.store(true, Ordering::Relaxed);
            chunk.mark_dirty(true);
            (pos, chunk)
        });
        level.write_chunks(chunks.to_vec()).await;
        level.shutdown().await;

        let level = air_level(folder.path());
        for pos in [kept, saved] {
            level.get_or_fetch_chunk(pos, |_| ()).await;
            assert_eq!(level.get_block_state(&at(pos)), gold);
            level.set_block_state(&at(pos), dirt);
        }
        level.exclude_chunks_from_save([kept]);
        assert!(level.is_chunk_save_excluded(&kept));
        assert!(!level.is_chunk_save_excluded(&saved));
        level.shutdown().await;

        let level = air_level(folder.path());
        for pos in [kept, saved] {
            level.get_or_fetch_chunk(pos, |_| ()).await;
        }
        assert_eq!(
            level.get_block_state(&at(kept)),
            gold,
            "the excluded chunk was saved"
        );
        assert_eq!(
            level.get_block_state(&at(saved)),
            dirt,
            "the other chunk was not saved"
        );
        level.shutdown().await;
    }

    /// Flips the bytes of the first chunk of an Anvil region, all but its length and compression.
    fn flip_anvil_chunk(path: &std::path::Path) {
        let mut file = std::fs::read(path).unwrap();
        let start = u32::from_be_bytes([0, file[0], file[1], file[2]]) as usize * 4096;
        let len = u32::from_be_bytes(file[start..start + 4].try_into().unwrap()) as usize;
        for byte in &mut file[start + 5..start + 4 + len] {
            *byte ^= 0xFF;
        }
        std::fs::write(path, &file).unwrap();
    }

    #[tokio::test]
    async fn chunks_that_cannot_be_converted_are_not_generated_anew() {
        let folder = TempDir::new().unwrap();
        let pos = Vector2::new(0, 0);
        let gold_pos = BlockPos::new(8, 100, 8);
        let gold = Block::GOLD_BLOCK.default_state.id;

        let level = air_level(folder.path());
        let chunk = ChunkData::empty_sync(pos.x, pos.y);
        chunk.set_block_absolute_y(8, 100, 8, gold);
        chunk.light_populated.store(true, Ordering::Relaxed);
        chunk.mark_dirty(true);
        level.write_chunks(vec![(pos, chunk)]).await;
        level.shutdown().await;

        let region_folder = level.level_folder.region_folder.clone();
        let anvil = ChunkConfig::Anvil(pumpkin_config::chunk::AnvilChunkConfig::default());
        crate::chunk::io::converter::convert_folder(&region_folder, &anvil, true).unwrap();
        let source = region_folder.join("r.0.0.mca");
        flip_anvil_chunk(&source);

        for _ in 0..3 {
            let level = air_level(folder.path());
            level.get_or_fetch_chunk(pos, |_| ()).await;
            assert!(level.is_chunk_unreadable(&pos));
            level.set_block_state(&gold_pos, Block::DIRT.default_state.id);
            level.shutdown().await;
            assert!(source.exists());
        }

        flip_anvil_chunk(&source);
        let level = air_level(folder.path());
        level.get_or_fetch_chunk(pos, |_| ()).await;
        assert!(!level.is_chunk_unreadable(&pos));
        assert_eq!(level.get_block_state(&gold_pos), gold);
        level.shutdown().await;
        assert!(!source.exists());
    }

    #[tokio::test]
    async fn dimension_paths_26_2() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path().to_path_buf();
        let config = LevelConfig::default();

        let overworld_level =
            Level::from_root_folder(&config, root.clone(), 0, Dimension::OVERWORLD);
        assert_eq!(
            overworld_level.level_folder.dim_folder,
            root.join("dimensions").join("minecraft").join("overworld")
        );
        assert_eq!(
            overworld_level.level_folder.region_folder,
            root.join("dimensions")
                .join("minecraft")
                .join("overworld")
                .join("region")
        );

        let nether_level = Level::from_root_folder(&config, root.clone(), 0, Dimension::THE_NETHER);
        assert_eq!(
            nether_level.level_folder.dim_folder,
            root.join("dimensions").join("minecraft").join("the_nether")
        );

        let end_level = Level::from_root_folder(&config, root.clone(), 0, Dimension::THE_END);
        assert_eq!(
            end_level.level_folder.dim_folder,
            root.join("dimensions").join("minecraft").join("the_end")
        );
    }

    #[tokio::test]
    async fn legacy_dimension_fallback() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path().to_path_buf();
        let config = LevelConfig::default();

        // Create legacy directories
        std::fs::create_dir_all(root.join("region")).unwrap();
        std::fs::create_dir_all(root.join("DIM-1").join("region")).unwrap();
        std::fs::create_dir_all(root.join("DIM1").join("region")).unwrap();

        let overworld_level =
            Level::from_root_folder(&config, root.clone(), 0, Dimension::OVERWORLD);
        assert_eq!(overworld_level.level_folder.dim_folder, root);

        let nether_level = Level::from_root_folder(&config, root.clone(), 0, Dimension::THE_NETHER);
        assert_eq!(nether_level.level_folder.dim_folder, root.join("DIM-1"));

        let end_level = Level::from_root_folder(&config, root.clone(), 0, Dimension::THE_END);
        assert_eq!(end_level.level_folder.dim_folder, root.join("DIM1"));
    }

    // Paper consumes LevelChunk.needsDecoration in the first loadCallback, so
    // ChunkLoadEvent.isNewChunk and ChunkPopulateEvent happen once per new chunk.
    #[tokio::test]
    async fn take_new_chunk_is_true_once_for_a_new_chunk() {
        let folder = TempDir::new().unwrap();
        let level = Level::from_root_folder(
            &LevelConfig::default(),
            folder.path().to_path_buf(),
            0,
            Dimension::OVERWORLD,
        );
        let new_pos = Vector2::new(2, 3);
        let old_pos = Vector2::new(4, 5);
        let new_chunk = ChunkData::empty(new_pos.x, new_pos.y);
        new_chunk.needs_decoration.store(true, Ordering::Release);
        level.loaded_chunks.insert(new_pos, Arc::new(new_chunk));
        level
            .loaded_chunks
            .insert(old_pos, Arc::new(ChunkData::empty(old_pos.x, old_pos.y)));

        assert!(level.take_new_chunk(&new_pos));
        assert!(!level.take_new_chunk(&new_pos));
        assert!(!level.take_new_chunk(&old_pos));
        assert!(!level.take_new_chunk(&Vector2::new(9, 9)));
    }
}
