//! Folia API phase 2 (FINAL §3.10, `impl_folia2.md`): plugin tasks that the regions run.
//!
//! A Folia-aware plugin schedules work for a location (`RegionScheduler`) or for an entity
//! (`EntityScheduler`). The region that owns the location or the entity runs it at its tick
//! start, in Folia's order (`MinecraftServer.tickServer` of Folia):
//!
//! 1. [`run_execute`] before the region's tick: `RegionScheduler.execute` tasks and schedules
//!    made from another thread (Folia's tick task queue drain);
//! 2. the region's player packets (`World::tick_in`);
//! 3. [`run_after_packets`]: the due location tasks (Folia's `FoliaRegionScheduler.tick`), then
//!    the entity schedulers of the entities the region owns (Paper's `EntityScheduler`).
//!
//! **Location tasks** are kept per world and region section, as Folia keeps them
//! (`tasksByDeadlineBySection`). Each section counts the location phases of its owner; a task is
//! due at `count + delay`. The count moves with the section on merges and splits, so no tick
//! offset is needed, and a region visits only the due entries. A task scheduled by the owning
//! region goes into its section at once; one scheduled from another thread waits for the owner's
//! next drain (Folia's `scheduleInternalOffRegion`), so both run in the same tick as in Folia.
//! Sections with tasks hold a footprint ticket ([`with_held`], Folia's
//! `REGION_SCHEDULER_API_HOLD`), so they get an owner; a task never runs without one.
//!
//! **Entity tasks** live in one scheduler per entity (Paper's `EntityScheduler`, the same code as
//! Folia's): its own tick count, the delayed tasks by deadline (insertion order inside one
//! deadline), the queue of tasks being executed. Whichever region owns the entity when it runs
//! its entity phase ticks the scheduler, so the tasks follow the entity across regions and
//! worlds and count only the ticks of the scheduler. An entity that Pumpkin removed (except for a
//! dimension change, and players only when they are offline) retires its scheduler: the retired
//! callbacks run instead, on the region that owned the entity last. Exactly one of a task's two
//! callbacks runs.
//!
//! The tasks call the plugin through [`PluginCall`]: as one core root each, like an event
//! dispatch (`PluginManager::run_plugin_task`). The [`Check`] given to the call runs inside the
//! root, right before the plugin: an entity task whose entity moved or went while the task
//! waited for the root is not run (it stays queued, as Paper's `executeTick` stops when the
//! entity leaves its thread).

use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use pumpkin_data::entity::EntityType;
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use super::region::{self, Region, WorldRegions};
use super::regionizer::{ChunkPos, RegionId, SectionPos};
use crate::entity::{EntityBase, RemovalReason};
use crate::server::Server;
use crate::world::World;

/// What became of a call of a plugin task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The plugin ran it (or failed inside it): done.
    Ran,
    /// Not run now: the [`Check`] said no, or the plugin still waits for the host call that runs
    /// this region. The task stays queued for its runner's next tick.
    Kept,
    /// Not run and never will be (the plugin is gone or disabled, the server stops).
    Dropped,
}

/// Asked inside the core root right before the plugin is called; false: [`Outcome::Kept`].
pub type Check = Arc<dyn Fn() -> bool + Send + Sync>;

/// A plugin task the host holds.
pub trait PluginCall: Send {
    /// Calls the plugin as one core root, if `check` (asked inside the root) allows it.
    fn call(&mut self, check: Check) -> Outcome;

    /// The host drops the task without calling it (its world is gone).
    fn release(self: Box<Self>) {}
}

/// A plugin task the host holds.
pub type PluginRun = Box<dyn PluginCall>;

/// A [`PluginCall`] made of a closure.
pub fn plugin_call(call: impl FnMut(Check) -> Outcome + Send + 'static) -> PluginRun {
    struct Closure<F>(F);
    impl<F: FnMut(Check) -> Outcome + Send> PluginCall for Closure<F> {
        fn call(&mut self, check: Check) -> Outcome {
            (self.0)(check)
        }
    }
    Box::new(Closure(call))
}

fn always() -> Check {
    static ALWAYS: LazyLock<Check> = LazyLock::new(|| Arc::new(|| true));
    ALWAYS.clone()
}

/// Calls `task`; a panic is logged and counts as run (the plugin code ran), so the queue around
/// it is not lost and the other callback of an entity task does not run as well.
fn call_guarded(task: &mut PluginRun, check: Check) -> Outcome {
    catch_unwind(AssertUnwindSafe(|| task.call(check))).unwrap_or_else(|_| {
        tracing::error!("A plugin region task panicked");
        Outcome::Ran
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Plugin tasks queued in all worlds (location and entity): a region tick start without any is
/// one load.
static QUEUED: AtomicUsize = AtomicUsize::new(0);

fn queued_add(count: usize) {
    QUEUED.fetch_add(count, Ordering::AcqRel);
}

fn queued_sub(count: usize) {
    QUEUED.fetch_sub(count, Ordering::AcqRel);
}

fn none_queued() -> bool {
    QUEUED.load(Ordering::Acquire) == 0
}

// ------------------------------------------------------------------------------------------
// Location tasks
// ------------------------------------------------------------------------------------------

enum ExecKind {
    /// `RegionScheduler.execute`.
    Run(PluginRun),
    /// A delayed task scheduled off the owning region: registered at the owner's drain.
    Register { delay: u64, task: PluginRun },
}

struct ExecEntry {
    chunk: ChunkPos,
    kind: ExecKind,
}

/// The location tasks of one region section (Folia: one entry of `tasksByDeadlineBySection`).
#[derive(Default)]
struct SectionTasks {
    /// Location phases of the section's owners since the section got tasks.
    count: u64,
    /// Tasks by the count they are due at; insertion order inside one deadline.
    due: BTreeMap<u64, Vec<PluginRun>>,
}

#[derive(Default)]
struct WorldTasks {
    shift: u32,
    /// The drain queue (all chunks of the world), in queue order.
    execute: Vec<ExecEntry>,
    sections: FxHashMap<SectionPos, SectionTasks>,
}

impl WorldTasks {
    fn insert_due(&mut self, section: SectionPos, delay: u64, task: PluginRun) {
        let tasks = self.sections.entry(section).or_default();
        tasks.due.entry(tasks.count + delay).or_default().push(task);
    }

    fn len(&self) -> usize {
        self.execute.len()
            + self
                .sections
                .values()
                .map(|tasks| tasks.due.values().map(Vec::len).sum::<usize>())
                .sum::<usize>()
    }
}

/// Per world instance id.
static WORLDS: LazyLock<DashMap<u64, Mutex<WorldTasks>>> = LazyLock::new(DashMap::new);

const fn corner(section: SectionPos, shift: u32) -> ChunkPos {
    ChunkPos::new(section.x << shift, section.z << shift)
}

/// Queues `task` for the region that owns `chunk` of `world` (Folia's `RegionScheduler`).
///
/// `delay` 0 runs it at the owner's next drain (`execute`), `delay` d ≥ 1 in the owner's d-th
/// location phase (`runDelayed(d)`), counted as Folia counts it: from the current one if this is
/// the owner's code before its location phase, else from the next one. False if `world` has no
/// regions; the caller then uses the global scheduler.
pub fn schedule_location(world: &World, chunk: ChunkPos, delay: u64, task: PluginRun) -> bool {
    let Some(regions) = world.regions() else {
        return false;
    };
    let shift = regions.owner_map().section_shift();
    let section = SectionPos::of_chunk(chunk, shift);
    let here = current_region()
        .filter(|region| region.world_instance == world.instance_id)
        .map(|region| region.id);
    let on_region = delay > 0 && here.is_some() && regions.owner_id(corner(section, shift)) == here;
    let entry = WORLDS.entry(world.instance_id).or_default();
    let mut tasks = lock(&entry);
    tasks.shift = shift;
    if on_region {
        tasks.insert_due(section, delay, task);
    } else {
        let kind = if delay == 0 {
            ExecKind::Run(task)
        } else {
            ExecKind::Register { delay, task }
        };
        tasks.execute.push(ExecEntry { chunk, kind });
    }
    drop(tasks);
    queued_add(1);
    true
}

/// The drain of `region` (Folia's `drainTasks`, the first thing of a region tick).
///
/// The `execute` tasks and the off-region schedules of its chunks, in queue order, the entries
/// queued when it starts. Called by the region at its tick start, in its serial element, after
/// the S8 tasks.
pub fn run_execute(regions: &WorldRegions, region: &Region) {
    if none_queued() {
        return;
    }
    let world_instance = region.world_instance;
    let taken = {
        let Some(entry) = WORLDS.get(&world_instance) else {
            return;
        };
        let mut tasks = lock(&entry);
        if tasks.execute.is_empty() {
            return;
        }
        let mut taken = Vec::new();
        let mut kept = Vec::with_capacity(tasks.execute.len());
        for exec in tasks.execute.drain(..) {
            if regions.owner_id(exec.chunk) == Some(region.id) {
                taken.push(exec);
            } else {
                kept.push(exec);
            }
        }
        tasks.execute = kept;
        taken
    };
    for ExecEntry { chunk, kind } in taken {
        match kind {
            ExecKind::Run(mut task) => {
                if call_guarded(&mut task, always()) == Outcome::Kept
                    && let Some(entry) = WORLDS.get(&world_instance)
                {
                    lock(&entry).execute.push(ExecEntry {
                        chunk,
                        kind: ExecKind::Run(task),
                    });
                    continue;
                }
                queued_sub(1);
            }
            ExecKind::Register { delay, task } => {
                if let Some(entry) = WORLDS.get(&world_instance) {
                    let mut tasks = lock(&entry);
                    let section = SectionPos::of_chunk(chunk, tasks.shift);
                    tasks.insert_due(section, delay, task);
                } else {
                    task.release();
                    queued_sub(1);
                }
            }
        }
    }
}

/// The location phase of `region` (Folia's `FoliaRegionScheduler.tick`): every section it owns
/// counts one, and the tasks due now run, in deadline then queue order.
fn run_location(regions: &WorldRegions, region: &Region) {
    let world_instance = region.world_instance;
    let mut due = Vec::new();
    {
        let Some(entry) = WORLDS.get(&world_instance) else {
            return;
        };
        let mut tasks = lock(&entry);
        let shift = tasks.shift;
        let mut emptied = Vec::new();
        for (section, section_tasks) in &mut tasks.sections {
            if regions.owner_id(corner(*section, shift)) != Some(region.id) {
                continue;
            }
            section_tasks.count += 1;
            while let Some(first) = section_tasks.due.first_entry() {
                if *first.key() > section_tasks.count {
                    break;
                }
                due.extend(first.remove().into_iter().map(|task| (*section, task)));
            }
            if section_tasks.due.is_empty() {
                emptied.push(*section);
            }
        }
        for section in emptied {
            tasks.sections.remove(&section);
        }
    }
    for (section, mut task) in due {
        if call_guarded(&mut task, always()) == Outcome::Kept
            && let Some(entry) = WORLDS.get(&world_instance)
        {
            lock(&entry).insert_due(section, 1, task);
            continue;
        }
        queued_sub(1);
    }
}

/// The chunks whose region sections hold location tasks.
///
/// A footprint ticket each, so they have an owner that runs them (Folia's `REGION_SCHEDULER_API_HOLD`). Not a chunk ticket: nothing
/// loads or ticks there.
#[must_use]
pub fn held_chunks(world_instance: u64) -> Vec<ChunkPos> {
    let Some(entry) = WORLDS.get(&world_instance) else {
        return Vec::new();
    };
    let tasks = lock(&entry);
    let shift = tasks.shift;
    let mut chunks: Vec<ChunkPos> = tasks
        .sections
        .keys()
        .map(|section| corner(*section, shift))
        .collect();
    chunks.extend(
        tasks
            .execute
            .iter()
            .map(|exec| corner(SectionPos::of_chunk(exec.chunk, shift), shift)),
    );
    chunks
}

/// `forced` plus [`held_chunks`], for the regionizer's footprint (`WorldRegions::sync_forced`).
/// Without plugin tasks `forced` itself.
#[must_use]
#[expect(
    clippy::implicit_hasher,
    reason = "the regionizer's forced set is an FxHashSet"
)]
pub fn with_held(
    world_instance: u64,
    forced: &FxHashSet<ChunkPos>,
) -> Cow<'_, FxHashSet<ChunkPos>> {
    if none_queued() {
        return Cow::Borrowed(forced);
    }
    let held = held_chunks(world_instance);
    if held.iter().all(|chunk| forced.contains(chunk)) {
        return Cow::Borrowed(forced);
    }
    let mut all = forced.clone();
    all.extend(held);
    Cow::Owned(all)
}

/// Releases the plugin tasks of a world that is gone (its entity schedulers retire through the
/// G phase of another world, as their entities are gone).
pub fn forget_world(world_instance: u64) {
    let Some((_, tasks)) = WORLDS.remove(&world_instance) else {
        return;
    };
    let tasks = tasks.into_inner().unwrap_or_else(PoisonError::into_inner);
    let mut released = 0;
    for exec in tasks.execute {
        let (ExecKind::Run(task) | ExecKind::Register { task, .. }) = exec.kind;
        task.release();
        released += 1;
    }
    for section in tasks.sections.into_values() {
        for task in section.due.into_values().flatten() {
            task.release();
            released += 1;
        }
    }
    queued_sub(released);
}

/// Number of queued location and `execute` tasks of a world.
#[must_use]
pub fn queued(world_instance: u64) -> usize {
    WORLDS
        .get(&world_instance)
        .map_or(0, |entry| lock(&entry).len())
}

// ------------------------------------------------------------------------------------------
// Entity tasks
// ------------------------------------------------------------------------------------------

struct EntityTask {
    run: PluginRun,
    retired: Option<PluginRun>,
}

/// Paper's `EntityScheduler` of one entity, held by the host.
struct EntitySched {
    uuid: Uuid,
    /// The Pumpkin entity (a new one after a dimension change of a non-player). Held strongly,
    /// as Paper's scheduler holds its `CraftEntity`, so a removal is seen at once (the world
    /// drops its own reference when it removes the entity).
    handle: Arc<dyn EntityBase>,
    /// Where it was last seen: world instance and chunk.
    world: u64,
    chunk: ChunkPos,
    /// Since when no live entity was found after a dimension change or a player transfer.
    lost_since: Option<Instant>,
    tick_count: u64,
    delayed: BTreeMap<u64, Vec<EntityTask>>,
    executing: VecDeque<EntityTask>,
    /// Retired: no task is accepted; `retiring` holds the retired callbacks still to run.
    retired: bool,
    retiring: VecDeque<PluginRun>,
}

impl EntitySched {
    fn is_empty(&self) -> bool {
        self.delayed.is_empty() && self.executing.is_empty() && self.retiring.is_empty()
    }
}

/// How long a missing entity (dimension change, player transfer) is looked for before it counts
/// as gone: one second, 20 ticks.
const LOST_FOR: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Registry {
    next: u64,
    /// In registration order (Paper's tick list order).
    by_seq: BTreeMap<u64, Arc<Mutex<EntitySched>>>,
    by_uuid: FxHashMap<Uuid, u64>,
}

static ENTITIES: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);

/// Where an entity scheduler's entity is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Whereabouts {
    Live {
        world: u64,
        chunk: ChunkPos,
    },
    /// Changing dimension (or a player between two worlds): not found right now.
    Moving,
    /// Removed for good: the scheduler retires.
    Gone,
}

/// The live entity with this UUID in any world (a removed copy in one world does not hide the
/// live one in another).
fn find_live(server: &Server, uuid: Uuid) -> Option<Arc<dyn EntityBase>> {
    for world in server.worlds.load().iter() {
        let found = world
            .get_player_by_uuid(uuid)
            .map(|player| player as Arc<dyn EntityBase>)
            .or_else(|| world.get_entity_by_uuid(uuid));
        if let Some(entity) = found
            && !entity.get_entity().is_removed()
        {
            return Some(entity);
        }
    }
    None
}

fn seen(sched: &mut EntitySched, entity: &Arc<dyn EntityBase>) -> Whereabouts {
    let base = entity.get_entity();
    sched.world = base.world.load().instance_id;
    sched.chunk = base.chunk_pos.load();
    sched.lost_since = None;
    Whereabouts::Live {
        world: sched.world,
        chunk: sched.chunk,
    }
}

/// Paper's rule (`Entity.setRemoved`): a removal retires the scheduler, except a dimension
/// change; a player's scheduler retires when the player leaves the server.
fn resolve(server: &Server, sched: &mut EntitySched) -> Whereabouts {
    if sched.retired {
        return Whereabouts::Gone;
    }
    let entity = Arc::clone(&sched.handle);
    let base = entity.get_entity();
    match base.removal_reason.load() {
        None => return seen(sched, &entity),
        Some(reason) => {
            let player = base.entity_type == &EntityType::PLAYER;
            if !player && reason != RemovalReason::ChangedDimension {
                return Whereabouts::Gone;
            }
        }
    }
    if let Some(entity) = find_live(server, sched.uuid) {
        sched.handle = Arc::clone(&entity);
        return seen(sched, &entity);
    }
    let since = *sched.lost_since.get_or_insert_with(Instant::now);
    if since.elapsed() > LOST_FOR {
        Whereabouts::Gone
    } else {
        Whereabouts::Moving
    }
}

/// Result of [`schedule_entity`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntitySchedule {
    /// Queued: either the task or its retired task will run.
    Queued,
    /// No live entity with this UUID, or its scheduler retired: nothing will run (Paper's
    /// `schedule` returns false).
    NotFound,
    /// The entity's world has no regions: the caller uses its own scheduler.
    NoRegions,
}

/// Queues `run` for entity `entity` (Paper's `EntityScheduler.schedule(run, retired, delay)`).
///
/// It runs at the `max(1, delay)`-th tick of the entity's scheduler from now, by the region that
/// owns the entity then; if the entity is removed first, `retired` runs instead.
pub fn schedule_entity(
    server: &Server,
    entity: Uuid,
    delay: u64,
    run: PluginRun,
    retired: Option<PluginRun>,
) -> EntitySchedule {
    let task = EntityTask { run, retired };
    let mut registry = lock(&ENTITIES);
    if let Some(seq) = registry.by_uuid.get(&entity)
        && let Some(sched) = registry.by_seq.get(seq)
    {
        let mut sched = lock(sched);
        if sched.retired {
            return EntitySchedule::NotFound;
        }
        let deadline = sched.tick_count + delay.max(1);
        sched.delayed.entry(deadline).or_default().push(task);
        drop(sched);
        queued_add(1);
        return EntitySchedule::Queued;
    }
    let Some(live) = find_live(server, entity) else {
        return EntitySchedule::NotFound;
    };
    let base = live.get_entity();
    if base.world.load().regions().is_none() {
        return EntitySchedule::NoRegions;
    }
    let mut sched = EntitySched {
        uuid: entity,
        handle: Arc::clone(&live),
        world: 0,
        chunk: ChunkPos::new(0, 0),
        lost_since: None,
        tick_count: 0,
        delayed: BTreeMap::new(),
        executing: VecDeque::new(),
        retired: false,
        retiring: VecDeque::new(),
    };
    seen(&mut sched, &live);
    sched.delayed.insert(delay.max(1), vec![task]);
    let seq = registry.next;
    registry.next += 1;
    registry.by_seq.insert(seq, Arc::new(Mutex::new(sched)));
    registry.by_uuid.insert(entity, seq);
    drop(registry);
    queued_add(1);
    EntitySchedule::Queued
}

/// What a runner does with one scheduler this tick.
enum Turn {
    Tick,
    Retire,
}

/// The schedulers that `owner` runs now in world `world_instance` (`None`: the G phase, which
/// only retires the schedulers of entities that went in chunks without owner or in a world that
/// is gone). In registration order.
fn turns(
    server: &Server,
    regions: &WorldRegions,
    world_instance: u64,
    owner: Option<RegionId>,
) -> Vec<(u64, Arc<Mutex<EntitySched>>, Turn)> {
    let registry = lock(&ENTITIES);
    if registry.by_seq.is_empty() {
        return Vec::new();
    }
    let worlds = server.worlds.load();
    let mut owners: FxHashMap<ChunkPos, Option<RegionId>> = FxHashMap::default();
    let mut owner_of = |chunk: ChunkPos| {
        *owners
            .entry(chunk)
            .or_insert_with(|| regions.owner_id(chunk))
    };
    let mut turns = Vec::new();
    for (seq, entry) in &registry.by_seq {
        let mut sched = lock(entry);
        match resolve(server, &mut sched) {
            Whereabouts::Live { world, chunk } => {
                if owner.is_some() && world == world_instance && owner_of(chunk) == owner {
                    turns.push((*seq, entry.clone(), Turn::Tick));
                }
            }
            Whereabouts::Moving => {}
            Whereabouts::Gone => {
                let mine = if sched.world == world_instance {
                    owner_of(sched.chunk) == owner
                } else {
                    // Its world is gone (or runs without regions): any G phase retires it.
                    owner.is_none()
                        && !worlds.iter().any(|world| {
                            world.instance_id == sched.world && world.regions().is_some()
                        })
                };
                if mine {
                    sched.retired = true;
                    turns.push((*seq, entry.clone(), Turn::Retire));
                }
            }
        }
    }
    turns
}

/// The check inside the root of an entity task: the entity still lives and `region` owns it.
fn owned_check(
    server: &Arc<Server>,
    regions: &Arc<WorldRegions>,
    sched: &Arc<Mutex<EntitySched>>,
    region: RegionId,
) -> Check {
    let (server, regions, sched) = (
        Arc::downgrade(server),
        Arc::downgrade(regions),
        Arc::downgrade(sched),
    );
    Arc::new(move || {
        let (Some(server), Some(regions), Some(sched)) =
            (server.upgrade(), regions.upgrade(), sched.upgrade())
        else {
            return false;
        };
        let mut sched = lock(&sched);
        match resolve(&server, &mut sched) {
            Whereabouts::Live { world, chunk } => {
                world == regions.world_instance() && regions.owner_id(chunk) == Some(region)
            }
            Whereabouts::Moving | Whereabouts::Gone => false,
        }
    })
}

/// Paper's `EntityScheduler.executeTick`: one tick of the scheduler; the tasks due join the
/// queue being executed, and the queue as it is now runs while the region owns the entity.
fn execute_tick(
    server: &Arc<Server>,
    regions: &Arc<WorldRegions>,
    region: RegionId,
    sched: &Arc<Mutex<EntitySched>>,
) {
    let count = {
        let mut guard = lock(sched);
        guard.tick_count += 1;
        let tick = guard.tick_count;
        if let Some(due) = guard.delayed.remove(&tick) {
            guard.executing.extend(due);
        }
        guard.executing.len()
    };
    for _ in 0..count {
        let task = {
            let mut guard = lock(sched);
            if guard.retired {
                break;
            }
            guard.executing.pop_front()
        };
        let Some(mut task) = task else {
            break;
        };
        match call_guarded(&mut task.run, owned_check(server, regions, sched, region)) {
            Outcome::Kept => {
                lock(sched).executing.push_front(task);
                break;
            }
            Outcome::Ran | Outcome::Dropped => queued_sub(1),
        }
    }
}

/// Paper's `EntityScheduler.retire`: the retired callbacks of the queue being executed, then of
/// the delayed tasks (by deadline; Paper's hash order is unspecified).
fn retire(sched: &Arc<Mutex<EntitySched>>) {
    {
        let mut guard = lock(sched);
        let delayed = std::mem::take(&mut guard.delayed);
        let tasks: Vec<_> = guard
            .executing
            .drain(..)
            .chain(delayed.into_values().flatten())
            .collect();
        for task in tasks {
            match task.retired {
                Some(retired) => guard.retiring.push_back(retired),
                None => queued_sub(1),
            }
        }
    }
    loop {
        let Some(mut retired) = lock(sched).retiring.pop_front() else {
            break;
        };
        if call_guarded(&mut retired, always()) == Outcome::Kept {
            lock(sched).retiring.push_front(retired);
            break;
        }
        queued_sub(1);
    }
}

/// Removes the schedulers that have nothing left (Paper takes them off its tick list).
fn prune(done: &[u64]) {
    if done.is_empty() {
        return;
    }
    let mut registry = lock(&ENTITIES);
    for seq in done {
        let empty = registry
            .by_seq
            .get(seq)
            .is_some_and(|sched| lock(sched).is_empty());
        if empty && let Some(sched) = registry.by_seq.remove(seq) {
            let uuid = lock(&sched).uuid;
            if registry.by_uuid.get(&uuid) == Some(seq) {
                registry.by_uuid.remove(&uuid);
            }
        }
    }
}

fn run_entities(
    server: &Arc<Server>,
    regions: &Arc<WorldRegions>,
    world_instance: u64,
    owner: Option<RegionId>,
) {
    let turns = turns(server, regions, world_instance, owner);
    let mut done = Vec::new();
    for (seq, sched, turn) in turns {
        match (turn, owner) {
            (Turn::Tick, Some(region)) => execute_tick(server, regions, region, &sched),
            (Turn::Retire, _) => retire(&sched),
            (Turn::Tick, None) => {}
        }
        if lock(&sched).is_empty() {
            done.push(seq);
        }
    }
    prune(&done);
}

/// Number of queued entity tasks (all worlds).
#[must_use]
pub fn queued_entity_tasks() -> usize {
    lock(&ENTITIES)
        .by_seq
        .values()
        .map(|sched| {
            let sched = lock(sched);
            sched.executing.len()
                + sched.retiring.len()
                + sched.delayed.values().map(Vec::len).sum::<usize>()
        })
        .sum()
}

// ------------------------------------------------------------------------------------------
// Hooks and ownership
// ------------------------------------------------------------------------------------------

/// The plugin task phases after the region's player packets.
///
/// The location phase, then the entity schedulers of the entities the region owns. Called by `World::tick_in` in region
/// scope, in the region's serial element.
pub fn run_after_packets(server: &Arc<Server>, regions: &Arc<WorldRegions>, region: &Region) {
    if none_queued() {
        return;
    }
    run_location(regions, region);
    if none_queued() {
        return;
    }
    run_entities(server, regions, region.world_instance, Some(region.id));
}

/// The G phase of world `world_instance`.
///
/// Retires the entity schedulers whose entity went in a
/// chunk without owner (or in a world that is gone). Location tasks wait for an owner, which
/// their footprint ticket brings ([`with_held`]).
pub fn run_unowned(server: &Arc<Server>, world_instance: u64, regions: &Arc<WorldRegions>) {
    if none_queued() {
        return;
    }
    run_entities(server, regions, world_instance, None);
}

/// The region whose code runs on this thread, else the one that took the main token for the
/// calling chain (Folia's "current region"). None on G, network and async threads.
fn current_region() -> Option<Arc<Region>> {
    region::current_innermost()
        .or_else(region::dispatch_region)
        .filter(|region| !region.is_dead())
}

/// Folia's `isOwnedByCurrentRegion(world, minChunkX, minChunkZ, maxChunkX, maxChunkZ)`.
///
/// Whether every region section in the box belongs to the current region. False without a current
/// region (G and other threads, as on Folia's global region thread). None if `world` has no
/// regions (the caller keeps the answer it has without regions).
#[must_use]
pub fn owns_area(world: &World, min: ChunkPos, max: ChunkPos) -> Option<bool> {
    let regions = world.regions()?;
    let Some(here) = current_region() else {
        return Some(false);
    };
    if here.world_instance != world.instance_id {
        return Some(false);
    }
    let shift = regions.owner_map().section_shift();
    let low = SectionPos::of_chunk(ChunkPos::new(min.x.min(max.x), min.y.min(max.y)), shift);
    let high = SectionPos::of_chunk(ChunkPos::new(min.x.max(max.x), min.y.max(max.y)), shift);
    for z in low.z..=high.z {
        for x in low.x..=high.x {
            // The lower-left chunk of the section, as Folia checks it.
            if regions.owner_id(corner(SectionPos::new(x, z), shift)) != Some(here.id) {
                return Some(false);
            }
        }
    }
    Some(true)
}

/// Folia's `isOwnedByCurrentRegion(entity)`: whether the current region owns the chunk the live
/// entity stands in. None if Pumpkin has no such live entity or its world has no regions.
#[must_use]
pub fn owns_entity(server: &Server, entity: Uuid) -> Option<bool> {
    let live = find_live(server, entity)?;
    let base = live.get_entity();
    let world = base.world.load_full();
    let chunk = base.chunk_pos.load();
    owns_area(&world, chunk, chunk)
}
