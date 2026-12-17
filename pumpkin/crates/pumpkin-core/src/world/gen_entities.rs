//! Entities that chunk generation makes (structure entities and the first creatures of a new
//! chunk), in region mode (FINAL §3.11 "structure / chunk-load entities", `map_cross` K3).
//!
//! The Spawn stage runs on a generation thread, outside every region. In `global` it puts the
//! entities into the world at once, as before. In region mode that would be a write into a
//! region's lists while the region ticks (`assert_owned` `add_entity` from a thread outside
//! the regions), so the entities are built there as before and then handed to the owner of
//! their chunk, the Folia way (`ChunkFullTask` runs on the region that owns the chunk): the
//! creatures and structure entities of one Spawn stage form one batch per chunk in the world's
//! inbox, published together once the stage handed out both. The owner adds the batches of its
//! chunks at the start of its next tick, in their order. A chunk without an owner waits until
//! it gets one (a loaded chunk gets one at the next G phase), or until no region of the world
//! can tick (lockstep G phase, a world without regions).
//!
//! A batch leaves the inbox under its lock, so it is added exactly once, by whichever of these
//! comes first: its owner; G (unowned, nothing ticks); the unload of its chunk's entities
//! (inside the unload, before the entities are serialized and removed, so they are saved with
//! the chunk); a save cut (inside the cut's chain, before the snapshot). At a world's shutdown
//! (server stop or world unload) the Spawn stage is paused first (no generation thread hands out
//! entities any more), then the inbox is sealed and what still waits is written into the
//! chunks' entity records after the entity save, the way vanilla keeps them in the proto chunk.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use pumpkin_util::math::vector2::Vector2;
use pumpkin_world::chunk::io::Dirtiable;
use rustc_hash::FxHashSet;

use super::World;
use crate::entity::EntityBase;
use crate::server::regions::access;
use crate::server::regions::region::{self, Region, WorldRegions};

/// How a generated entity enters the world: the way it does in `global`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GenAdd {
    /// [`World::spawn_entity_non_save`] (the creatures of chunk generation).
    Fresh,
    /// [`World::add_entity_silent`] (structure entities).
    Silent,
}

pub type GenEntities = Vec<(GenAdd, Arc<dyn EntityBase>)>;

/// The generated entities of one chunk, in generation order.
pub struct GenBatch {
    id: u64,
    chunk: Vector2<i32>,
    entities: GenEntities,
}

#[derive(Default)]
struct InboxState {
    batches: Vec<GenBatch>,
    /// Set at the world's shutdown: nothing is taken in any more.
    sealed: bool,
}

/// The generated entities that wait for the owner of their chunk.
#[derive(Default)]
pub struct GenEntityInbox {
    next_id: AtomicU64,
    state: Mutex<InboxState>,
}

impl GenEntityInbox {
    fn lock(&self) -> std::sync::MutexGuard<'_, InboxState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `Err` (the entities back) once the inbox is sealed.
    fn push(&self, chunk: Vector2<i32>, entities: GenEntities) -> Result<(), GenEntities> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut state = self.lock();
        if state.sealed {
            return Err(entities);
        }
        state.batches.push(GenBatch {
            id,
            chunk,
            entities,
        });
        Ok(())
    }

    /// Takes the batches whose chunk `wanted` accepts, in their order. `wanted` runs without the
    /// inbox lock (it looks up owners: no lock order with the regions' locks); a batch another
    /// taker took meanwhile is not taken twice.
    fn take_where(&self, wanted: impl Fn(Vector2<i32>) -> bool) -> Vec<GenBatch> {
        let candidates: Vec<(u64, Vector2<i32>)> = {
            let state = self.lock();
            if state.batches.is_empty() {
                return Vec::new();
            }
            state
                .batches
                .iter()
                .map(|batch| (batch.id, batch.chunk))
                .collect()
        };
        let ids: FxHashSet<u64> = candidates
            .into_iter()
            .filter(|(_, chunk)| wanted(*chunk))
            .map(|(id, _)| id)
            .collect();
        if ids.is_empty() {
            return Vec::new();
        }
        let mut state = self.lock();
        let (taken, kept) = std::mem::take(&mut state.batches)
            .into_iter()
            .partition(|batch| ids.contains(&batch.id));
        state.batches = kept;
        taken
    }

    /// Seals the inbox and takes everything in it.
    fn seal(&self) -> Vec<GenBatch> {
        let mut state = self.lock();
        state.sealed = true;
        std::mem::take(&mut state.batches)
    }

    fn is_empty(&self) -> bool {
        self.lock().batches.is_empty()
    }

    /// Generated entities that wait for their owner.
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        self.lock()
            .batches
            .iter()
            .map(|batch| batch.entities.len())
            .sum()
    }

    /// Batches that wait.
    #[cfg(test)]
    pub(crate) fn batches(&self) -> usize {
        self.lock().batches.len()
    }
}

thread_local! {
    /// The creatures a generation thread made for a chunk in region mode, until the Spawn stage
    /// hands out the chunk's structure entities right after them: both enter as one batch, so
    /// no owner tick or save sees one half of the stage.
    static STAGED_CREATURES: RefCell<Option<(Weak<World>, GenEntities)>> =
        const { RefCell::new(None) };
}

/// Per world instance: the records of the entities handed to an owner, as they were then
/// (tests compare them with what entered).
#[cfg(test)]
static HANDED: std::sync::LazyLock<
    dashmap::DashMap<u64, Vec<(uuid::Uuid, pumpkin_nbt::compound::NbtCompound)>>,
> = std::sync::LazyLock::new(dashmap::DashMap::new);

impl World {
    /// Whether an entity that generation made for `chunk` must wait for the chunk's owner
    /// instead of entering the world now: in region mode, unless the calling code may write the
    /// chunk itself (a chain that borrowed its owner, e.g. `/place`, or the owner's own code).
    /// An unowned chunk waits too (see the module).
    pub(crate) fn generated_entities_wait(&self, chunk: Vector2<i32>) -> bool {
        let Some(regions) = self.regions.get() else {
            return false;
        };
        if access::borrow_chunk_for_current_chain(self, chunk) {
            return false;
        }
        let here = region::with_current_in(self.instance_id, |region| region.map(|r| r.id));
        here.is_none() || here != regions.owner_id(chunk)
    }

    /// Puts a generated entity into the world now, the way `global` does.
    pub(crate) fn add_generated_now(&self, how: GenAdd, entity: Arc<dyn EntityBase>) {
        match how {
            GenAdd::Fresh => self.spawn_entity_non_save(entity),
            GenAdd::Silent => {
                self.add_entity_silent(entity);
            }
        }
    }

    /// Keeps the creatures of a Spawn stage on this generation thread until the stage hands
    /// out its structure entities ([`Self::take_staged_creatures`]).
    pub(crate) fn stage_generated_creatures(self: &Arc<Self>, creatures: GenEntities) {
        let stale = STAGED_CREATURES.with(|staged| {
            staged
                .borrow_mut()
                .replace((Arc::downgrade(self), creatures))
        });
        // A stage that never handed out its structure entities (not the case today): its
        // creatures still enter.
        if let Some((world, creatures)) = stale
            && let Some(world) = world.upgrade()
        {
            world.add_generated(creatures);
        }
    }

    /// The creatures [`Self::stage_generated_creatures`] kept for this world.
    pub(crate) fn take_staged_creatures(self: &Arc<Self>) -> GenEntities {
        let staged = STAGED_CREATURES.with(|staged| {
            let mut staged = staged.borrow_mut();
            if staged
                .as_ref()
                .is_some_and(|(world, _)| std::ptr::eq(world.as_ptr(), Arc::as_ptr(self)))
            {
                staged.take()
            } else {
                None
            }
        });
        staged.map(|(_, creatures)| creatures).unwrap_or_default()
    }

    /// Hands generated entities of `chunk`, in order, to the chunk's owner (see the module).
    fn queue_generated(&self, chunk: Vector2<i32>, entities: GenEntities) {
        if entities.is_empty() {
            return;
        }
        #[cfg(test)]
        {
            let mut handed = HANDED.entry(self.instance_id).or_default();
            for (_, entity) in &entities {
                let mut nbt = pumpkin_nbt::compound::NbtCompound::new();
                entity.write_nbt(&mut nbt);
                handed.push((entity.get_entity().entity_uuid, nbt));
            }
        }
        if let Err(entities) = self.generated_entities.push(chunk, entities) {
            // Only after the shutdown paused the Spawn stage and its wait timed out: the
            // entities' chunk may be saved without them.
            tracing::error!(
                "{} generated entities of chunk {chunk:?} came after the world's final save and \
                 are not saved",
                entities.len()
            );
        }
    }

    /// Puts generated entities into the world: each now if [`Self::generated_entities_wait`]
    /// lets it, else with the following ones of its chunk as one batch for the owner (a Spawn
    /// stage's entities all stand in its chunk, so that is one batch).
    pub(crate) fn add_generated(self: &Arc<Self>, entities: GenEntities) {
        let mut batch: Option<(Vector2<i32>, GenEntities)> = None;
        for (how, entity) in entities {
            let chunk = entity.get_entity().chunk_pos.load();
            if !self.generated_entities_wait(chunk) {
                if let Some((chunk, waiting)) = batch.take() {
                    self.queue_generated(chunk, waiting);
                }
                self.add_generated_now(how, entity);
                continue;
            }
            match &mut batch {
                Some((current, waiting)) if *current == chunk => waiting.push((how, entity)),
                _ => {
                    if let Some((chunk, waiting)) = batch.take() {
                        self.queue_generated(chunk, waiting);
                    }
                    batch = Some((chunk, vec![(how, entity)]));
                }
            }
        }
        if let Some((chunk, waiting)) = batch {
            self.queue_generated(chunk, waiting);
        }
    }

    fn add_batches(&self, batches: Vec<GenBatch>) {
        for batch in batches {
            for (how, entity) in batch.entities {
                self.add_generated_now(how, entity);
            }
        }
    }

    /// The owner's part, at the start of its tick, as its serial code: the batches of the
    /// chunks `region` owns.
    pub(crate) fn add_owned_generated(&self, regions: &WorldRegions, region: &Region) {
        if self.generated_entities.is_empty() {
            return;
        }
        let batches = self
            .generated_entities
            .take_where(|chunk| regions.owner_id(chunk) == Some(region.id));
        self.add_batches(batches);
    }

    /// The G phase's part: the batches of chunks without an owner, only while no region of the
    /// world ticks (lockstep G phase, a world without regions); with free loops they wait for
    /// an owner.
    pub(crate) fn add_unowned_generated(&self, regions: &WorldRegions) {
        if self.generated_entities.is_empty() || regions.any_ticking() {
            return;
        }
        let batches = self
            .generated_entities
            .take_where(|chunk| regions.owner_id(chunk).is_none());
        self.add_batches(batches);
    }

    /// The entity unload's part: the batches of the chunks it unloads enter right before it
    /// takes the chunks' entities out and serializes them, inside the unload's own protection
    /// (the core root that borrowed the owners, or the chunk-system write).
    pub(crate) fn add_unloading_generated(&self, chunks: &FxHashSet<Vector2<i32>>) {
        if self.generated_entities.is_empty() {
            return;
        }
        let batches = self
            .generated_entities
            .take_where(|chunk| chunks.contains(&chunk));
        if batches.is_empty() {
            return;
        }
        region::chunk_system_write(|| self.add_batches(batches));
    }

    /// A save cut's part, on the cut's chain (which borrowed every region it saves): the batches
    /// of every chunk `skip` does not name (those of a region the cut leaves out wait).
    pub(crate) fn add_cut_generated(&self, skip: &dyn Fn(Vector2<i32>) -> bool) {
        if self.generated_entities.is_empty() {
            return;
        }
        let batches = self.generated_entities.take_where(|chunk| !skip(chunk));
        self.add_batches(batches);
    }

    /// The first half of the shutdown's part (region mode): no Spawn stage starts any more and
    /// those that run end, then the inbox is sealed and what waits is returned for
    /// [`Self::store_generated_records`].
    pub(crate) async fn seal_generated(&self) -> Vec<GenBatch> {
        if !self
            .level
            .pause_spawn_stage(std::time::Duration::from_secs(10))
            .await
        {
            tracing::warn!(
                "a Spawn stage of chunk generation did not end within 10 s at the shutdown; its \
                 entities may be lost"
            );
        }
        self.generated_entities.seal()
    }

    /// The second half: the waiting entities are written into their chunks' entity records,
    /// after the entity save (which rebuilds the records of live chunks), so they are loaded
    /// with the chunk next time. Batches of a region excluded from the save stay unsaved, like
    /// that region's chunks.
    pub(crate) async fn store_generated_records(&self, batches: Vec<GenBatch>) {
        if batches.is_empty() {
            return;
        }
        let excluded = |chunk: Vector2<i32>| {
            self.regions
                .get()
                .and_then(|regions| regions.owner_id(chunk))
                .is_some_and(crate::server::save_cut::is_excluded)
        };
        let entities: Vec<Arc<dyn EntityBase>> = batches
            .into_iter()
            .filter(|batch| !excluded(batch.chunk))
            .flat_map(|batch| batch.entities.into_iter().map(|(_, entity)| entity))
            .collect();
        for (pos, records) in super::entity_records_by_chunk(&entities, &|_| false) {
            let chunk = self.level.get_entity_chunk(pos).await;
            let mut data = chunk.data.lock().unwrap_or_else(PoisonError::into_inner);
            if super::merge_entity_records(&mut data, false, records) {
                chunk.mark_dirty(true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, PoisonError};

    use pumpkin_data::chunk::Biome;
    use pumpkin_data::dimension::Dimension;
    use pumpkin_data::game_rules::{GameRule, GameRuleValue};
    use pumpkin_nbt::compound::NbtCompound;
    use pumpkin_nbt::tag::NbtTag;
    use pumpkin_util::math::vector2::Vector2;
    use pumpkin_util::math::vector3::Vector3;
    use pumpkin_world::world::WorldPortalExt;
    use rustc_hash::{FxHashMap, FxHashSet};

    use super::{GenAdd, HANDED};
    use crate::entity::r#type::load_static_entity_from_nbt;
    use crate::server::regions::gate::{OwnershipChecks, with_ownership_checks};
    use crate::server::regions::region::with_region;
    use crate::server::regions::regionizer::RegionizerConfig;
    use crate::server::regions::roots::test_roots::{MAIN_TOKEN_TESTS, roots};
    use crate::server::regions::tasks;
    use crate::world::{World, WorldPortal};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const MINE: Vector2<i32> = Vector2::new(0, 0);
    const THEIRS: Vector2<i32> = Vector2::new(1000, 0);

    fn load(world: &World, chunks: &[Vector2<i32>]) {
        for chunk in chunks {
            world.level.loaded_chunks.insert(
                *chunk,
                pumpkin_world::chunk::ChunkData::empty_sync(chunk.x, chunk.y),
            );
        }
    }

    fn pos_list(x: f64, y: f64, z: f64) -> NbtTag {
        NbtTag::List(vec![
            NbtTag::Double(x),
            NbtTag::Double(y),
            NbtTag::Double(z),
        ])
    }

    /// Records like those the structures write: a mineshaft chest minecart, a monument's elder
    /// guardian, a village's villager (`ProtoChunk::add_structure_entity` drops the UUIDs).
    fn structure_records(chunk: Vector2<i32>) -> Vec<(NbtCompound, &'static Biome)> {
        let (bx, bz) = (f64::from(chunk.x * 16), f64::from(chunk.y * 16));
        let mut minecart = NbtCompound::new();
        minecart.put_string("id", "minecraft:chest_minecart".to_string());
        minecart.put_string(
            "LootTable",
            "minecraft:chests/abandoned_mineshaft".to_string(),
        );
        minecart.put_long("LootTableSeed", 42);
        minecart.put("Pos", pos_list(bx + 2.5, 30.5, bz + 2.5));
        let mut guardian = NbtCompound::new();
        guardian.put_string("id", "minecraft:elder_guardian".to_string());
        guardian.put_bool("PersistenceRequired", true);
        guardian.put("Pos", pos_list(bx + 8.5, 50.0, bz + 8.5));
        let mut villager = NbtCompound::new();
        villager.put_string("id", "minecraft:villager".to_string());
        villager.put("Pos", pos_list(bx + 12.5, 70.0, bz + 3.5));
        [minecart, guardian, villager]
            .into_iter()
            .map(|record| (record, &Biome::PLAINS))
            .collect()
    }

    /// A chunk-generation creature (a cow) in `chunk`, as the natural spawner hands it out.
    fn creature(world: &Arc<World>, chunk: Vector2<i32>) -> Result<super::GenEntities, String> {
        let mut cow = NbtCompound::new();
        cow.put_string("id", "minecraft:cow".to_string());
        let pos = Vector3::new(
            f64::from(chunk.x * 16) + 5.5,
            64.0,
            f64::from(chunk.y * 16) + 5.5,
        );
        let entity = load_static_entity_from_nbt(&cow, pos, world).ok_or("cow")?;
        entity.init_data_tracker();
        Ok(vec![(GenAdd::Fresh, entity)])
    }

    /// One Spawn stage of `chunk` on a generation thread: its creature, then its structures.
    fn spawn_stage(world: &Arc<World>, chunk: Vector2<i32>) -> Result<(), String> {
        world.stage_generated_creatures(creature(world, chunk)?);
        WorldPortal(world.clone()).spawn_structure_entities(structure_records(chunk));
        Ok(())
    }

    /// (type, block position) of every live entity in `chunk`, in list order.
    fn live_in(world: &World, chunk: Vector2<i32>) -> Vec<(String, (i32, i32, i32))> {
        world
            .entities
            .load()
            .iter()
            .map(|entity| entity.get_entity())
            .filter(|base| base.chunk_pos.load() == chunk)
            .map(|base| {
                let pos = base.block_pos.load().0;
                (
                    base.entity_type.resource_name.to_string(),
                    (pos.x, pos.y, pos.z),
                )
            })
            .collect()
    }

    fn records_in(world: &World, chunk: Vector2<i32>) -> Vec<NbtCompound> {
        world
            .level
            .get_entity_chunk_sync(&chunk)
            .map(|chunk| {
                chunk
                    .data
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            })
            .unwrap_or_default()
    }

    fn id_of(record: &NbtCompound) -> String {
        record
            .get_string("id")
            .map(ToString::to_string)
            .unwrap_or_default()
    }

    /// K3: the entities a generation thread makes while the owner of their chunk ticks wait for
    /// the owner (no ownership violation) and enter once at its next tick start, creatures and
    /// structure entities of one stage as one batch, in `global`'s order; another region does
    /// not add them; an unowned chunk waits while a region ticks and enters when none does; a
    /// save cut's add and a skipping cut; the entity unload of a chunk adds its waiting batch
    /// and saves it; work on an unowned chunk waits while a region ticks.
    #[tokio::test(flavor = "multi_thread")]
    #[expect(clippy::too_many_lines, reason = "one scenario, step by step")]
    async fn generated_entities_wait_for_the_owner_and_enter_once() -> TestResult {
        let folder = tempfile::tempdir()?;
        let global = crate::entity::ai::test_support::world(&folder);
        let unowned = Vector2::new(-500, 0);
        load(&global, &[MINE, THEIRS]);
        spawn_stage(&global, THEIRS)?;
        let expected = live_in(&global, THEIRS);
        assert_eq!(expected.len(), 4, "global adds them at once: {expected:?}");
        assert_eq!(expected[0].0, "cow", "the creature first, as in global");

        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        load(&world, &[MINE, THEIRS]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        let mine = regions.region_of_chunk(MINE).ok_or("mine")?;
        let theirs = regions.region_of_chunk(THEIRS).ok_or("theirs")?;
        let tasks_before = tasks::queued(world.instance_id);

        let world_for_gen = world.clone();
        let regions_for_gen = regions.clone();
        // A generation thread, while a region ticks, with the debug check that panics.
        let generated = std::thread::spawn(move || {
            with_ownership_checks(OwnershipChecks::Panic, || {
                let _ticking = regions_for_gen.ticking_guard();
                catch_unwind(AssertUnwindSafe(|| {
                    spawn_stage(&world_for_gen, THEIRS)?;
                    spawn_stage(&world_for_gen, unowned)
                }))
                .map_err(|_| "panicked".to_string())
                .and_then(|result| result)
            })
        })
        .join()
        .map_err(|_| "generation thread")?;
        generated?;
        assert_eq!(world.ownership_violations(), 0, "no ownership violation");
        assert!(live_in(&world, THEIRS).is_empty(), "nothing entered yet");
        assert_eq!(world.generated_entities.waiting(), 8);
        assert_eq!(
            world.generated_entities.batches(),
            2,
            "one batch per Spawn stage"
        );
        assert_eq!(tasks::queued(world.instance_id), tasks_before, "no task");

        with_ownership_checks(OwnershipChecks::Panic, || {
            let _ticking = regions.ticking_guard();
            with_region(&mine, || world.add_owned_generated(&regions, &mine));
            assert!(live_in(&world, THEIRS).is_empty(), "not mine");
            with_region(&theirs, || world.add_owned_generated(&regions, &theirs));
            // With free loops a region ticks: G leaves the unowned chunk alone.
            world.add_unowned_generated(&regions);
        });
        assert_eq!(
            live_in(&world, THEIRS),
            expected,
            "same entities, same order"
        );
        assert!(live_in(&world, unowned).is_empty(), "unowned waits");
        world.add_unowned_generated(&regions);
        assert_eq!(live_in(&world, unowned).len(), 4, "no region ticks: G adds");
        assert_eq!(world.generated_entities.waiting(), 0);
        with_region(&theirs, || world.add_owned_generated(&regions, &theirs));
        assert_eq!(live_in(&world, THEIRS).len(), 4, "never twice");

        // A save cut adds a waiting batch; the owner then finds nothing.
        std::thread::spawn({
            let world = world.clone();
            move || spawn_stage(&world, MINE)
        })
        .join()
        .map_err(|_| "generation thread")??;
        assert_eq!(world.generated_entities.waiting(), 4);
        world.add_cut_generated(&|_| false);
        assert_eq!(live_in(&world, MINE).len(), 4);
        with_region(&mine, || world.add_owned_generated(&regions, &mine));
        assert_eq!(live_in(&world, MINE).len(), 4, "exactly once");
        // A cut that leaves the owner out keeps its batch.
        std::thread::spawn({
            let world = world.clone();
            move || spawn_stage(&world, MINE)
        })
        .join()
        .map_err(|_| "generation thread")??;
        world.add_cut_generated(&|chunk| chunk == MINE);
        assert_eq!(world.generated_entities.waiting(), 4);
        with_region(&mine, || world.add_owned_generated(&regions, &mine));
        assert_eq!(live_in(&world, MINE).len(), 8);
        assert_eq!(world.generated_entities.waiting(), 0);

        // The entity unload of a chunk adds its waiting batch and saves it with the chunk.
        let unloading = Vector2::new(-700, 0);
        std::thread::spawn({
            let world = world.clone();
            move || spawn_stage(&world, unloading)
        })
        .join()
        .map_err(|_| "generation thread")??;
        world
            .unload_entities_in_chunks(&FxHashSet::from_iter([unloading]))
            .await;
        assert_eq!(world.generated_entities.waiting(), 0, "taken by the unload");
        assert!(live_in(&world, unloading).is_empty(), "unloaded");
        let saved: Vec<String> = records_in(&world, unloading).iter().map(id_of).collect();
        assert_eq!(
            saved,
            [
                "minecraft:cow",
                "minecraft:chest_minecart",
                "minecraft:elder_guardian",
                "minecraft:villager"
            ],
            "saved with the chunk, in order"
        );

        // S8 work on an unowned chunk waits while a region ticks, and runs when none does.
        let ran = Arc::new(AtomicBool::new(false));
        let ticking = regions.ticking_guard();
        let ran_by_task = ran.clone();
        world.run_as_owner(Vector2::new(-900, 0), move || {
            ran_by_task.store(true, Ordering::SeqCst);
        });
        drop(ticking);
        assert!(!ran.load(Ordering::SeqCst), "queued while a region ticks");
        tasks::run_unowned(world.instance_id, &regions);
        assert!(ran.load(Ordering::SeqCst));
        Ok(())
    }

    /// K3/K5 at a shutdown (no cut, a world unload in config region mode): the Spawn stage is
    /// paused, what waits is written into the chunks' entity records (owned and unowned) and
    /// loads with them; entities a late stage hands out after the seal never enter the world.
    #[tokio::test(flavor = "multi_thread")]
    async fn waiting_generated_entities_are_saved_at_shutdown() -> TestResult {
        let folder = tempfile::tempdir()?;
        let owned = Vector2::new(3, 3);
        let unowned = Vector2::new(-400, 7);
        let world = crate::entity::ai::test_support::world(&folder);
        load(&world, &[owned]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        assert!(regions.owner_id(owned).is_some());
        let gen_world = world.clone();
        std::thread::spawn(move || {
            spawn_stage(&gen_world, owned)?;
            spawn_stage(&gen_world, unowned)
        })
        .join()
        .map_err(|_| "generation thread")??;
        assert_eq!(world.generated_entities.waiting(), 8);
        world.shutdown().await;
        assert!(world.level.spawn_stage_paused());
        assert_eq!(world.generated_entities.waiting(), 0);
        let late_world = world.clone();
        std::thread::spawn(move || spawn_stage(&late_world, owned))
            .join()
            .map_err(|_| "generation thread")??;
        assert_eq!(world.generated_entities.waiting(), 0, "sealed");
        assert!(live_in(&world, owned).is_empty(), "never entered");
        drop(world);
        let reopened = crate::entity::ai::test_support::world(&folder);
        let mut saved = Vec::new();
        for chunk in [owned, unowned] {
            let entity_chunk = reopened.level.get_entity_chunk(chunk).await;
            let ids: Vec<String> = entity_chunk
                .data
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .map(id_of)
                .collect();
            saved.push(ids);
        }
        reopened.level.shutdown().await;
        for ids in saved {
            assert_eq!(
                ids,
                [
                    "minecraft:cow",
                    "minecraft:chest_minecart",
                    "minecraft:elder_guardian",
                    "minecraft:villager"
                ]
            );
        }
        Ok(())
    }

    /// K3/K5: a save cut adds the waiting batches of an owned and of an unowned chunk on its
    /// chain while regions tick (no ownership violation) and saves them; nothing waits after.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_save_cut_saves_waiting_batches_of_owned_and_unowned_chunks() -> TestResult {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        let (owned, unowned) = (Vector2::new(0, 0), Vector2::new(600, 0));
        load(&world, &[owned]);
        world.level.mark_chunks_as_newly_watched(&[owned, unowned]);
        for chunk in [owned, unowned] {
            let entity_chunk = world.level.get_entity_chunk(chunk).await;
            let _ = world.activate_entity_chunk(&entity_chunk);
        }
        let regions = world.enable_regions(RegionizerConfig::default())?;
        assert!(server.plugin_manager.install_core_roots(roots()));
        assert!(server.saves_take_cut());
        assert!(regions.owner_id(owned).is_some() && regions.owner_id(unowned).is_none());
        let gen_world = world.clone();
        std::thread::spawn(move || {
            spawn_stage(&gen_world, owned)?;
            spawn_stage(&gen_world, unowned)
        })
        .join()
        .map_err(|_| "generation thread")??;
        let ticking = regions.ticking_guard();
        server.save_all().await?;
        drop(ticking);
        assert_eq!(world.ownership_violations(), 0);
        assert_eq!(world.generated_entities.waiting(), 0);
        for chunk in [owned, unowned] {
            assert_eq!(live_in(&world, chunk).len(), 4, "entered in the cut");
            assert_eq!(records_in(&world, chunk).len(), 4, "and saved by it");
        }
        for world in server.worlds.load().iter() {
            world.level.shutdown().await;
        }
        Ok(())
    }

    /// Chunks of the seed-0 overworld with structure entities (`assets/tests/structure_starts.json`):
    /// the plains village at chunk (-67, 76), the monument at (-71, -15) (its elder guardians),
    /// the mineshaft at (-98, 6) (chest minecarts) and the shipwreck at (-91, -9). The first two
    /// get owners in the region runs, the others stay unowned.
    fn structure_chunks() -> (Vec<Vector2<i32>>, Vec<Vector2<i32>>) {
        let area = |x0: i32, z0: i32, x1: i32, z1: i32| {
            (x0..=x1).flat_map(move |x| (z0..=z1).map(move |z| Vector2::new(x, z)))
        };
        let owned = area(-68, 75, -66, 77)
            .chain(area(-73, -17, -70, -14))
            .collect();
        let unowned = area(-99, 5, -97, 7).chain(area(-92, -9, -91, -8)).collect();
        (owned, unowned)
    }

    /// One live entity: type, exact position, loot table and seed.
    #[derive(Clone, Debug, PartialEq)]
    struct Generated {
        kind: String,
        pos: (f64, f64, f64),
        loot: Option<(String, i64)>,
    }

    struct Run {
        /// Per chunk, in list order.
        by_chunk: FxHashMap<Vector2<i32>, Vec<Generated>>,
        violations: u64,
    }

    fn generated(entity: &Arc<dyn crate::entity::EntityBase>) -> Generated {
        let base = entity.get_entity();
        let mut nbt = NbtCompound::new();
        entity.write_nbt(&mut nbt);
        let pos = base.pos.load();
        Generated {
            kind: base.entity_type.resource_name.to_string(),
            pos: (pos.x, pos.y, pos.z),
            loot: nbt.get_string("LootTable").map(|table| {
                (
                    table.to_string(),
                    nbt.get_long("LootTableSeed").unwrap_or_default(),
                )
            }),
        }
    }

    /// Generates the structure chunks in a fresh test server. With `regions`, the world runs in
    /// region scope with the first chunk group owned; during the whole generation one region
    /// "ticks" on this thread (so every write of a generation thread would be reported, the
    /// debug checks panic by default) and a ticker thread runs the owners' tick-start part
    /// again and again. Then the owners and G add what waits. Checks that every entity handed
    /// to an owner entered exactly once with the record it had when it was handed over.
    async fn generate(regions: bool, spawn_mobs: bool) -> Result<Run, Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        assert!(world.set_game_rule(&GameRule::SpawnMobs, GameRuleValue::Bool(spawn_mobs)));
        let (owned, unowned) = structure_chunks();
        let world_regions = if regions {
            load(&world, &[Vector2::new(-80, 30)]);
            let world_regions = world.enable_regions(RegionizerConfig::default())?;
            world_regions.loaded(owned.iter().copied());
            assert!(
                owned
                    .iter()
                    .all(|chunk| world_regions.owner_id(*chunk).is_some())
            );
            assert!(
                unowned
                    .iter()
                    .all(|chunk| world_regions.owner_id(*chunk).is_none())
            );
            Some(world_regions)
        } else {
            None
        };
        let stop = Arc::new(AtomicBool::new(false));
        let ticker = world_regions.as_ref().map(|regions| {
            let (regions, world, stop) = (regions.clone(), world.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    for region in regions.regions() {
                        let _ticking = regions.ticking_guard();
                        with_ownership_checks(OwnershipChecks::Panic, || {
                            with_region(&region, || world.add_owned_generated(&regions, &region));
                        });
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            })
        });
        let ticking = world_regions
            .as_ref()
            .map(|regions| regions.ticking_guard());
        let fetch = futures::future::join_all(owned.iter().chain(&unowned).map(|chunk| {
            let level = world.level.clone();
            let chunk = *chunk;
            async move { level.get_or_fetch_chunk(chunk, |_| ()).await }
        }));
        let fetched = tokio::time::timeout(std::time::Duration::from_mins(25), fetch).await;
        stop.store(true, Ordering::Release);
        if let Some(ticker) = ticker {
            ticker.join().map_err(|_| "the ticker thread panicked")?;
        }
        fetched.map_err(|_| "generation timed out (a generation thread may have panicked)")?;
        drop(ticking);
        if let Some(regions) = &world_regions {
            for region in regions.regions() {
                with_region(&region, || world.add_owned_generated(regions, &region));
            }
            world.add_unowned_generated(regions);
            assert_eq!(world.generated_entities.waiting(), 0, "every batch entered");
            let handed = HANDED
                .remove(&world.instance_id)
                .map(|(_, handed)| handed)
                .unwrap_or_default();
            assert!(!handed.is_empty(), "entities were handed to owners");
            let live = world.entities.load();
            for (uuid, record) in handed {
                let matching: Vec<_> = live
                    .iter()
                    .filter(|entity| entity.get_entity().entity_uuid == uuid)
                    .collect();
                assert_eq!(matching.len(), 1, "entity {uuid} entered once");
                let mut now = NbtCompound::new();
                matching[0].write_nbt(&mut now);
                assert_eq!(now, record, "entity {uuid} entered as it was handed over");
            }
        }
        let mut uuids = std::collections::HashSet::new();
        let mut by_chunk: FxHashMap<Vector2<i32>, Vec<Generated>> = FxHashMap::default();
        for entity in world.entities.load().iter() {
            let base = entity.get_entity();
            assert!(
                uuids.insert(base.entity_uuid),
                "entity {} twice",
                base.entity_uuid
            );
            by_chunk
                .entry(base.chunk_pos.load())
                .or_default()
                .push(generated(entity));
        }
        let violations = world.ownership_violations();
        for world in server.worlds.load().iter() {
            world.level.shutdown().await;
        }
        Ok(Run {
            by_chunk,
            violations,
        })
    }

    fn count(run: &Run, kind: &str) -> usize {
        run.by_chunk
            .values()
            .flatten()
            .filter(|entity| entity.kind == kind)
            .count()
    }

    /// Per chunk, the live entities in list order without the chest minecarts, and the chest
    /// minecarts' loot tables and seeds (sorted): one mineshaft chest minecart of these chunks
    /// lands on one of two blocks from one generation to the next, in `global` too (r1, r2 and
    /// f2 saw both, with the same loot seed), a worldgen matter of its own.
    type Normalized = (
        FxHashMap<Vector2<i32>, Vec<Generated>>,
        Vec<Option<(String, i64)>>,
    );

    fn normalized(run: &Run) -> Normalized {
        let mut fixed = FxHashMap::default();
        let mut carts = Vec::new();
        for (chunk, list) in &run.by_chunk {
            let mut kept = Vec::new();
            for entity in list {
                if entity.kind == "chest_minecart" {
                    carts.push(entity.loot.clone());
                } else {
                    kept.push(entity.clone());
                }
            }
            if !kept.is_empty() {
                fixed.insert(*chunk, kept);
            }
        }
        carts.sort();
        (fixed, carts)
    }

    /// K3 with real generation: the village, monument, mineshaft and shipwreck chunks of seed 0
    /// generated in region scope (owned and unowned chunks) while regions tick report no
    /// ownership violation, every entity enters once as it was built, and each chunk gets the
    /// same entities in the same order with the same exact positions as in `global`, the chest
    /// minecarts the same loot tables and seeds ([`normalized`]). With the first creatures of
    /// chunk generation on, the structure entities stay and every creature enters once.
    #[tokio::test(flavor = "multi_thread")]
    async fn region_generation_adds_structure_entities_like_global() -> TestResult {
        assert!(
            !cfg!(debug_assertions) || crate::server::regions::gate::checks_enabled(),
            "debug builds check ownership"
        );
        let global = generate(false, false).await?;
        let regions = generate(true, false).await?;
        assert!(
            count(&global, "villager") > 0
                && count(&global, "elder_guardian") > 0
                && count(&global, "chest_minecart") > 0,
            "the structures have entities"
        );
        assert_eq!(regions.violations, 0, "no ownership violation");
        let (global_fixed, global_carts) = normalized(&global);
        let (region_fixed, region_carts) = normalized(&regions);
        for (chunk, list) in &global_fixed {
            assert_eq!(
                region_fixed.get(chunk),
                Some(list),
                "chunk {chunk:?}: the same entities as global"
            );
        }
        assert_eq!(region_fixed.len(), global_fixed.len(), "no other chunk");
        assert_eq!(region_carts, global_carts, "the same chest minecarts");

        let with_mobs = generate(true, true).await?;
        assert_eq!(
            with_mobs.violations, 0,
            "no ownership violation with creatures"
        );
        for kind in ["villager", "elder_guardian", "chest_minecart", "iron_golem"] {
            assert!(
                count(&with_mobs, kind) >= count(&global, kind),
                "{kind} with creatures"
            );
        }
        Ok(())
    }
}
