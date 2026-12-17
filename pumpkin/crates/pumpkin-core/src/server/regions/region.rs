//! Region records and the per-region hot structures (FINAL §3.3, §3.4), step S6.
//!
//! Data stays where it is: entity and player lists, block entities and scheduled ticks remain in
//! the world. A region owns the drained per-tick structures that would couple regions if they
//! were shared ([`RegionHot`]), its own game time `rt`, its gate and its statistics.
//!
//! [`WorldRegions`] is one world's region side: the regionizer (behind a short lock), the shared
//! owner map, the region records and the footprint feed. A world has one only while it runs in
//! region scope ([`crate::world::World::enable_regions`]); in `global` mode nothing here is built
//! and every hot structure is the world's own.
//!
//! Which region a write belongs to:
//! - by position (block events, unsent block changes, torch toggles, raids): the owner of the
//!   chunk, through [`WorldRegions::region_of_chunk`]; an unowned chunk falls back to the world's
//!   structure, and the lockstep G phase moves what waits there to the owner once the chunk has
//!   one (block events, torch toggles, loaded-chunk changes; unsent changes are flushed);
//! - by the running code (`tick_spawns`, `handling_tick`, the time a mechanic reads): the region
//!   whose element or serial tick code runs on this thread ([`with_region`], [`current_in`]).
//!
//! S7 makes the regionizer live: the chunk system reports ticket edges
//! ([`WorldRegions::ticket_listener`]), and the lockstep G phase applies pending merges
//! ([`WorldRegions::apply_pending_merges`]) and splits ([`WorldRegions::try_split`]). Neither moves
//! entities, players, block entities or scheduled ticks; only the hot structures move
//! ([`RegionHot::take_where`], [`RegionHot::put`]): block events merged by sequence number, unsent
//! changes unioned, torch toggles shifted to the surviving clock, loaded-chunk changes appended.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use arc_swap::{ArcSwap, ArcSwapOption};
use crossbeam::queue::SegQueue;
use dashmap::DashMap;
use pumpkin_data::BlockStateId;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::chunk_system::FootprintListener;
use pumpkin_world::level::LoadedChunkChange;
use rustc_hash::{FxHashMap, FxHashSet};

use super::clock::{ClockId, clocks};
use super::gate::RegionGate;
use super::regionizer::{
    ChunkPos, FootprintKind, OwnerMap, RegionId, RegionLifecycle, Regionizer, RegionizerConfig,
};
use crate::block::BlockEvent;
use crate::entity::EntityBase;
use crate::server::tick_stats::TickStats;
use crate::world::World;
use crate::world::natural_spawner::SpawnState;

/// [`Region::state`]: not ticking, may be scheduled.
pub const STATE_FREE: u8 = 0;
/// [`Region::state`]: a driver (or the lockstep pass) runs its tick.
pub const STATE_TICKING: u8 = 1;
/// [`Region::state`]: a merge holds it (S7).
pub const STATE_MERGING: u8 = 2;
/// [`Region::state`]: waits for a pending merge before its next tick (S7).
pub const STATE_MERGE_WAIT: u8 = 3;
/// [`Region::state`]: absorbed or removed; [`Region::dead_into`] names the survivor, if any.
pub const STATE_DEAD: u8 = 4;

/// The block-event queue of a region: vanilla's `blockEvents` (an event that still waits is not
/// added again), each entry with its world-wide sequence number, so two queues merge back into
/// one order (S7).
#[derive(Default)]
pub struct RegionBlockEvents {
    events: VecDeque<(u64, BlockEvent)>,
    waiting: FxHashSet<BlockEvent>,
}

impl RegionBlockEvents {
    /// Adds `event` with sequence number `seq`, unless the same event still waits.
    pub fn push(&mut self, seq: u64, event: BlockEvent) {
        if self.waiting.insert(event) {
            self.events.push_back((seq, event));
        }
    }

    /// The oldest event and its sequence number.
    pub fn pop(&mut self) -> Option<(u64, BlockEvent)> {
        let (seq, event) = self.events.pop_front()?;
        self.waiting.remove(&event);
        Some((seq, event))
    }

    /// Keeps the events that `keep` accepts.
    pub fn retain(&mut self, keep: impl Fn(&BlockEvent) -> bool) {
        self.events.retain(|(_, event)| keep(event));
        self.waiting.retain(keep);
    }

    /// The waiting events in queue order, with their sequence numbers.
    pub fn iter(&self) -> impl Iterator<Item = &(u64, BlockEvent)> {
        self.events.iter()
    }

    /// Number of waiting events.
    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// True when no event waits.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Takes the events that `moves` accepts, in queue order; the others stay in their order.
    pub fn take_where(&mut self, moves: impl Fn(&BlockEvent) -> bool) -> Vec<(u64, BlockEvent)> {
        let mut taken = Vec::new();
        let mut kept = VecDeque::with_capacity(self.events.len());
        for (seq, event) in self.events.drain(..) {
            if moves(&event) {
                self.waiting.remove(&event);
                taken.push((seq, event));
            } else {
                kept.push_back((seq, event));
            }
        }
        self.events = kept;
        taken
    }

    /// Merges `incoming` into the queue by sequence number (FINAL §3.3 "merge by seq"). An
    /// event that already waits is not added again; the one with the smaller number stays.
    pub fn merge_by_seq(&mut self, incoming: Vec<(u64, BlockEvent)>) {
        if incoming.is_empty() {
            return;
        }
        let mut all: Vec<(u64, BlockEvent)> = self.events.drain(..).collect();
        all.extend(incoming);
        all.sort_by_key(|(seq, _)| *seq);
        self.waiting.clear();
        for (seq, event) in all {
            self.push(seq, event);
        }
    }

    /// The per-tick invariant: queue order is sequence order.
    #[must_use]
    pub fn is_sorted_by_seq(&self) -> bool {
        self.events
            .iter()
            .zip(self.events.iter().skip(1))
            .all(|((a, _), (b, _))| a < b)
    }
}

/// The drained per-tick structures of one region (FINAL §3.3).
///
/// Empty between ticks except the block events that wait for a chunk to tick, the unsent changes
/// of writes made between ticks, and the torch toggles.
#[derive(Default)]
pub struct RegionHot {
    /// Vanilla `blockEvents` for the region's chunks.
    pub block_events: Mutex<RegionBlockEvents>,
    /// Block changes not yet sent to clients, for the region's chunks.
    pub unsent: Mutex<HashMap<BlockPos, BlockStateId>>,
    /// Entities spawned during this region's entity turns, with their turn order.
    pub tick_spawns: Mutex<Vec<(u64, i32)>>,
    /// Vanilla `ServerLevel.handlingTick` for this region.
    pub handling_tick: AtomicBool,
    /// Recent redstone torch toggles in the region's chunks (game times, region clock).
    pub torch_toggles: Mutex<FxHashMap<BlockPos, Vec<u64>>>,
    /// Loaded/unloaded chunk changes routed to this region, consumed by its
    /// `update_active_chunks` at today's position.
    pub pending_chunk_changes: SegQueue<LoadedChunkChange>,
}

/// Hot-structure entries taken out of one region for another (merge, split) or for the world
/// (entries whose chunk lost its owner).
#[derive(Default)]
pub struct HotParts {
    /// Block events with their sequence numbers, in sequence order.
    pub block_events: Vec<(u64, BlockEvent)>,
    /// Unsent block changes.
    pub unsent: Vec<(BlockPos, BlockStateId)>,
    /// Torch toggle times on the source region's clock.
    pub torch_toggles: Vec<(BlockPos, Vec<u64>)>,
    /// Loaded-chunk changes, in arrival order.
    pub chunk_changes: Vec<LoadedChunkChange>,
    /// `tick_spawns` (empty between ticks; moved only with everything).
    pub tick_spawns: Vec<(u64, i32)>,
}

impl std::fmt::Debug for HotParts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HotParts")
            .field("block_events", &self.block_events.len())
            .field("unsent", &self.unsent.len())
            .field("torch_toggles", &self.torch_toggles.len())
            .field("chunk_changes", &self.chunk_changes.len())
            .field("tick_spawns", &self.tick_spawns.len())
            .finish()
    }
}

impl HotParts {
    /// True when nothing was taken.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.block_events.is_empty()
            && self.unsent.is_empty()
            && self.torch_toggles.is_empty()
            && self.chunk_changes.is_empty()
            && self.tick_spawns.is_empty()
    }
}

/// `time + shift`, clamped to the clock's range.
fn shift_time(time: u64, shift: i64) -> u64 {
    i64::try_from(time)
        .unwrap_or(i64::MAX)
        .saturating_add(shift)
        .max(0) as u64
}

const fn chunk_of(change: LoadedChunkChange) -> ChunkPos {
    let (LoadedChunkChange::Loaded(pos) | LoadedChunkChange::Unloaded(pos)) = change;
    pos
}

impl RegionHot {
    /// Takes the entries positioned in the chunks that `moves` accepts. `tick_spawns` carry no
    /// position and stay (they are empty between ticks); [`Self::take_all`] takes them too.
    /// Callers serialize with the loaded-chunk-change router (see [`WorldRegions`]).
    pub fn take_where(&self, moves: impl Fn(ChunkPos) -> bool) -> HotParts {
        let block_events = self
            .block_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take_where(|event| moves(event.pos.chunk_position()));
        let unsent = {
            let mut map = self.unsent.lock().unwrap_or_else(PoisonError::into_inner);
            let keys: Vec<BlockPos> = map
                .keys()
                .filter(|pos| moves(pos.chunk_position()))
                .copied()
                .collect();
            keys.into_iter()
                .filter_map(|pos| map.remove(&pos).map(|state| (pos, state)))
                .collect()
        };
        let torch_toggles = {
            let mut map = self
                .torch_toggles
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let keys: Vec<BlockPos> = map
                .keys()
                .filter(|pos| moves(pos.chunk_position()))
                .copied()
                .collect();
            keys.into_iter()
                .filter_map(|pos| map.remove(&pos).map(|times| (pos, times)))
                .collect()
        };
        let mut chunk_changes = Vec::new();
        let mut kept = Vec::new();
        while let Some(change) = self.pending_chunk_changes.pop() {
            if moves(chunk_of(change)) {
                chunk_changes.push(change);
            } else {
                kept.push(change);
            }
        }
        for change in kept {
            self.pending_chunk_changes.push(change);
        }
        HotParts {
            block_events,
            unsent,
            torch_toggles,
            chunk_changes,
            tick_spawns: Vec::new(),
        }
    }

    /// Takes everything (an absorbed or removed region).
    pub fn take_all(&self) -> HotParts {
        let mut parts = self.take_where(|_| true);
        parts.tick_spawns = std::mem::take(
            &mut *self
                .tick_spawns
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        parts
    }

    /// Adds entries taken from another region whose clock is `torch_shift` ticks behind this
    /// region's: block events merged by sequence number, unsent changes unioned (this region's
    /// entry wins), torch times shifted onto this clock, changes appended.
    pub fn put(&self, parts: HotParts, torch_shift: i64) {
        self.block_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .merge_by_seq(parts.block_events);
        if !parts.unsent.is_empty() {
            let mut map = self.unsent.lock().unwrap_or_else(PoisonError::into_inner);
            for (pos, state) in parts.unsent {
                map.entry(pos).or_insert(state);
            }
        }
        if !parts.torch_toggles.is_empty() {
            let mut map = self
                .torch_toggles
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for (pos, times) in parts.torch_toggles {
                let entry = map.entry(pos).or_default();
                entry.extend(times.into_iter().map(|t| shift_time(t, torch_shift)));
                entry.sort_unstable();
            }
        }
        for change in parts.chunk_changes {
            self.pending_chunk_changes.push(change);
        }
        if !parts.tick_spawns.is_empty() {
            self.tick_spawns
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(parts.tick_spawns);
        }
    }

    /// Moves every torch toggle time by `shift` ticks (the region's clock jumped on a merge).
    pub fn shift_torch_toggles(&self, shift: i64) {
        if shift == 0 {
            return;
        }
        let mut map = self
            .torch_toggles
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for times in map.values_mut() {
            for time in times.iter_mut() {
                *time = shift_time(*time, shift);
            }
        }
    }
}

/// One region of one world.
pub struct Region {
    /// Global id, never reused.
    pub id: RegionId,
    /// The world the region belongs to.
    pub world: Weak<World>,
    /// [`World::instance_id`] of that world, to match the thread's region context.
    pub world_instance: u64,
    /// Elements and borrows (FINAL §3.9).
    pub gate: Arc<RegionGate>,
    /// The region's own game time (Folia's redstone time), FINAL §3.8.
    pub rt: AtomicI64,
    /// The region's clock in the [`super::clock::ClockTable`] (FINAL §3.8, S10): a fresh clock
    /// per region, replaced when a merge moves the region's time. Entities and players adopt it
    /// at their turn ([`crate::entity::stamps::adopt_clock`]).
    pub clock: AtomicU32,
    /// Test only: how far `sync_lockstep_clocks` keeps this region behind the pass's time, so a
    /// lockstep test can run a lagging region (the stand-in for S9's `/regions debug sleep`).
    #[cfg(test)]
    pub test_lag: AtomicI64,
    /// Region passes run (normal or frozen), the region's `tick_count`.
    pub region_tick: AtomicU64,
    /// The region's tick durations.
    pub stats: TickStats,
    /// Per-region hot structures.
    pub hot: RegionHot,
    /// Active chunks this region owns, rebuilt by its `update_active_chunks`.
    pub chunk_set: ArcSwap<FxHashSet<ChunkPos>>,
    /// `STATE_*`.
    pub state: AtomicU8,
    /// With [`STATE_DEAD`]: the region that absorbed this one (0: removed).
    pub dead_into: AtomicU64,
    /// The region's natural-spawn state (mob caps over its chunks), rebuilt by its
    /// `update_active_chunks` while its world has several regions. `None`: the world's
    /// `spawn_state` (the only region of a world uses that one, as `global` does).
    pub spawn_state: ArcSwapOption<SpawnState>,
    /// Debug (`/regions debug sleep`, FINAL §5 S9 independence test): every tick of the region
    /// sleeps this long after its work, outside its elements.
    pub debug_sleep_ms: AtomicU64,
    /// `region_tick` at the last split check (the count at birth until the first check), so a
    /// region whose loop runs at another pace than G still gets one check per
    /// `split_check_interval` ticks.
    pub split_checked_at: AtomicU64,
    /// The region this one was split from (0: none, a new region), so the loops can give the
    /// child its parent's schedule.
    pub parent: AtomicU64,
    /// When the region's last tick on a driver started ([`super::scheduler::mono_nanos`];
    /// `i64::MIN`: none since its last lockstep tick). A lockstep pass right after a switch from
    /// free skips a region that has just ticked on its driver, so it does not tick twice in one
    /// period.
    pub last_free_tick_nanos: AtomicI64,
    /// Inside an admitted tick ([`AdmittedTick`]): of its free loop, of a lockstep pass
    /// (parallel or serial) or of the frozen players' pass. Set under the regionizer lock, so
    /// every footprint change sees it ([`WorldRegions::holds`]).
    pub admitted: AtomicBool,
    /// sandfix: the deadline of the free tick the region runs or ran last (the loops' clock,
    /// [`super::scheduler::RegionLoops`]; `i64::MIN`: none yet), for the portal copy hand-off
    /// between regions (`crate::entity::region_portal`).
    pub tick_deadline_nanos: AtomicI64,
}

/// A region's admission to tick ([`WorldRegions::begin_concurrent_tick`],
/// [`WorldRegions::admit_pass`], [`WorldRegions::admit_serial`]); ends it when dropped.
pub struct AdmittedTick(Arc<Region>);

impl AdmittedTick {
    /// The admitted region.
    #[must_use]
    pub const fn region(&self) -> &Arc<Region> {
        &self.0
    }
}

impl Drop for AdmittedTick {
    fn drop(&mut self) {
        self.0.admitted.store(false, Ordering::Release);
    }
}

impl Region {
    /// A live region with game time `rt`.
    #[must_use]
    pub fn new(
        id: RegionId,
        world: Weak<World>,
        world_instance: u64,
        gate: Arc<RegionGate>,
        rt: i64,
    ) -> Self {
        Self {
            id,
            world,
            world_instance,
            gate,
            rt: AtomicI64::new(rt),
            clock: AtomicU32::new(super::clock::clocks().create(0).0),
            #[cfg(test)]
            test_lag: AtomicI64::new(0),
            region_tick: AtomicU64::new(0),
            stats: TickStats::new(),
            hot: RegionHot::default(),
            chunk_set: ArcSwap::from_pointee(FxHashSet::default()),
            state: AtomicU8::new(STATE_FREE),
            dead_into: AtomicU64::new(0),
            spawn_state: ArcSwapOption::empty(),
            debug_sleep_ms: AtomicU64::new(0),
            split_checked_at: AtomicU64::new(0),
            parent: AtomicU64::new(0),
            last_free_tick_nanos: AtomicI64::new(i64::MIN),
            admitted: AtomicBool::new(false),
            tick_deadline_nanos: AtomicI64::new(i64::MIN),
        }
    }

    /// The region's game time.
    #[must_use]
    pub fn game_time(&self) -> i64 {
        self.rt.load(Ordering::Relaxed)
    }

    /// The region's clock id.
    #[must_use]
    pub fn clock_id(&self) -> ClockId {
        ClockId(self.clock.load(Ordering::Acquire))
    }

    /// How many ticks the region's clock is behind the world clock, as last measured.
    #[must_use]
    pub fn lag(&self) -> i64 {
        clocks().lag(self.clock_id())
    }

    /// Measures the clock's lag against `world_ref`, the world time the region's time is
    /// compared with at this point (the lockstep target: the world age before the world's step
    /// of this pass). Region drivers call it at the start of each region tick (S9).
    pub fn refresh_lag(&self, world_ref: i64) {
        clocks().set_lag(self.clock_id(), world_ref - self.game_time());
    }

    /// Gives the region a fresh clock whose time is `shift` ticks ahead of the old one (its
    /// `rt` jumps by `shift`): the old clock freezes onto the new one, so stamps of entities
    /// still on it move by exactly `shift` at their next turn.
    fn jump_clock(&self, shift: i64) {
        let old = self.clock_id();
        let new = clocks().create(clocks().lag(old) - shift);
        clocks().freeze_with_offset(old, new, shift);
        self.clock.store(new.0, Ordering::Release);
    }

    /// The test lag (0 outside tests).
    #[inline]
    #[allow(clippy::missing_const_for_fn)]
    fn lockstep_lag(&self) -> i64 {
        #[cfg(test)]
        {
            self.test_lag.load(Ordering::Relaxed)
        }
        #[cfg(not(test))]
        {
            0
        }
    }

    /// True once the region was absorbed or removed.
    #[must_use]
    pub fn is_dead(&self) -> bool {
        self.state.load(Ordering::Acquire) == STATE_DEAD
    }
}

impl std::fmt::Debug for Region {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Region")
            .field("id", &self.id)
            .field("rt", &self.game_time())
            .field("state", &self.state.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

thread_local! {
    /// The regions whose code runs on this thread, innermost last.
    static CURRENT: RefCell<Vec<Arc<Region>>> = const { RefCell::new(Vec::new()) };
    /// Depth of [`chunk_system_write`] on this thread.
    static CHUNK_SYSTEM: Cell<u32> = const { Cell::new(0) };
}

/// Runs `f` as a write of the chunk system, which `assert_owned` accepts while regions tick.
///
/// These are: making the saved entities of a loaded chunk live, or putting the entities of an
/// unloaded or unreadable chunk back into storage, from the chunk sender or a world task
/// (FINAL §3.11 "structure / chunk-load entities", "chunk unload of entities").
///
/// S6 interim: these tasks run as today, concurrently with the tick, exactly like they run
/// concurrently with a `global` world tick. S8 replaces them with a `RegionTask` to the owner
/// (or a core root), and this exemption goes away. Never hold it across an `await`.
pub fn chunk_system_write<R>(f: impl FnOnce() -> R) -> R {
    struct Leave;
    impl Drop for Leave {
        fn drop(&mut self) {
            CHUNK_SYSTEM.set(CHUNK_SYSTEM.get() - 1);
        }
    }
    CHUNK_SYSTEM.set(CHUNK_SYSTEM.get() + 1);
    let _leave = Leave;
    f()
}

/// Whether this thread runs inside [`chunk_system_write`].
#[must_use]
pub fn in_chunk_system_write() -> bool {
    CHUNK_SYSTEM.get() > 0
}

/// The region whose code runs on this thread (innermost), if any.
#[must_use]
pub fn current_region_id() -> Option<RegionId> {
    CURRENT.with_borrow(|stack| stack.last().map(|region| region.id))
}

/// Runs `f` as code of `region` on this thread: its elements and serial tick code. Nests; the
/// previous context is restored, also when `f` unwinds.
pub fn with_region<R>(region: &Arc<Region>, f: impl FnOnce() -> R) -> R {
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            CURRENT.with_borrow_mut(Vec::pop);
        }
    }
    CURRENT.with_borrow_mut(|stack| stack.push(Arc::clone(region)));
    let _pop = Pop;
    f()
}

/// The innermost region of world `world_instance` whose code runs on this thread.
#[must_use]
pub fn current_in(world_instance: u64) -> Option<Arc<Region>> {
    CURRENT.with_borrow(|stack| {
        stack
            .iter()
            .rev()
            .find(|region| region.world_instance == world_instance)
            .cloned()
    })
}

/// The innermost region of any world whose code runs on this thread (S11: the loop whose
/// numbers a plugin call from region code sees).
#[must_use]
pub fn current_innermost() -> Option<Arc<Region>> {
    CURRENT.with_borrow(|stack| stack.last().cloned())
}

/// The time context of the chain that runs on this thread ([`set_chain_time`]), in any world
/// (S11: the region a plugin chain without region code on its thread works in).
#[must_use]
pub fn chain_time_region() -> Option<Arc<Region>> {
    let chain = super::borrow::current_chain()?;
    let context = CHAIN_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    context
        .as_ref()
        .filter(|(held, region)| *held == chain && !region.is_dead())
        .map(|(_, region)| Arc::clone(region))
}

/// Like [`current_in`], without cloning the record.
pub fn with_current_in<R>(world_instance: u64, f: impl FnOnce(Option<&Region>) -> R) -> R {
    CURRENT.with_borrow(|stack| {
        f(stack
            .iter()
            .rev()
            .find(|region| region.world_instance == world_instance)
            .map(|region| &**region))
    })
}

/// The time context of the chain that holds the main token (FINAL §3.8, §3.9.3 step 3; S10
/// review fix): the region whose time the chain's mechanics read while they run in it.
///
/// Set by the chain's borrows ([`super::access::ensure`] for a target with one owner, and the
/// lazy borrow at core write entry points) to the owner of what the chain touches now; cleared
/// for a target with several owners or none, and when the chain ends
/// ([`super::borrow::MainToken::release`]). Keyed by chain, not by thread: a host op can move
/// between threads at an `await`. Plugin-visible time (Bukkit `getFullTime`, the Wasm world-age
/// getter) reads the world clock and never this.
static CHAIN_TIME: Mutex<Option<(super::gate::ChainId, Arc<Region>)>> = Mutex::new(None);

/// Sets the time context of `chain` to `region` (`None`: the world clock).
pub fn set_chain_time(chain: super::gate::ChainId, region: Option<&Arc<Region>>) {
    let mut context = CHAIN_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    match region {
        Some(region) => {
            if context
                .as_ref()
                .is_none_or(|(held, current)| *held != chain || current.id != region.id)
            {
                *context = Some((chain, Arc::clone(region)));
            }
        }
        None => {
            if context.as_ref().is_some_and(|(held, _)| *held == chain) {
                *context = None;
            }
        }
    }
}

/// `chain` ended: its time context and its dispatching region go.
pub fn clear_chain_time(chain: super::gate::ChainId) {
    set_chain_time(chain, None);
    set_dispatch_region(chain, None);
}

/// The region whose code took the main token for the chain that holds it (S11 FIX): an event or
/// command a region tick dispatches. Only plugin-visible numbers read it ([`dispatch_region`],
/// `stats::calling_region`), for handler code that runs on a thread without the region on its
/// stack but inside the chain.
static DISPATCH_REGION: Mutex<Option<(super::gate::ChainId, Arc<Region>)>> = Mutex::new(None);

/// Records that region code (`region`, the innermost on the admitting thread) took the main
/// token for `chain`; `None` clears what is recorded for `chain`.
pub fn set_dispatch_region(chain: super::gate::ChainId, region: Option<Arc<Region>>) {
    let mut slot = DISPATCH_REGION
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    match region {
        Some(region) => *slot = Some((chain, region)),
        None => {
            if slot.as_ref().is_some_and(|(held, _)| *held == chain) {
                *slot = None;
            }
        }
    }
}

/// The region that dispatched the chain running on this thread ([`set_dispatch_region`]).
#[must_use]
pub fn dispatch_region() -> Option<Arc<Region>> {
    let chain = super::borrow::current_chain()?;
    let slot = DISPATCH_REGION
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    slot.as_ref()
        .filter(|(held, region)| *held == chain && !region.is_dead())
        .map(|(_, region)| Arc::clone(region))
}

/// The region whose time mechanics of world `world_instance` read on this thread.
///
/// That is the innermost region whose code runs here ([`with_current_in`]), else the time context of the
/// chain that runs here ([`set_chain_time`]), else none (the world clock).
pub fn with_time_region_in<R>(world_instance: u64, f: impl FnOnce(Option<&Region>) -> R) -> R {
    let mut f = Some(f);
    let inner = with_current_in(world_instance, |region| {
        region.map(|region| (f.take().expect("called once"))(Some(region)))
    });
    if let Some(result) = inner {
        return result;
    }
    let f = f.take().expect("called once");
    let Some(chain) = super::borrow::current_chain() else {
        return f(None);
    };
    let region = {
        let context = CHAIN_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        context
            .as_ref()
            .filter(|(held, region)| {
                *held == chain && region.world_instance == world_instance && !region.is_dead()
            })
            .map(|(_, region)| Arc::clone(region))
    };
    f(region.as_deref())
}

/// Creates and retires region records for the regionizer (FINAL §3.2: `on_created` before the
/// id reaches the owner map).
struct Lifecycle {
    records: Arc<DashMap<RegionId, Arc<Region>>>,
    world: Weak<World>,
    world_instance: u64,
}

impl RegionLifecycle for Lifecycle {
    fn on_created(&mut self, region: RegionId, parent: Option<RegionId>) {
        // A split child copies its parent's time; a new region starts at the world's age.
        let rt = parent
            .and_then(|parent| self.records.get(&parent).map(|r| r.game_time()))
            .or_else(|| self.world.upgrade().map(|world| world.world_clock_age()))
            .unwrap_or(0);
        let gate = super::borrow::main_token().new_gate(region);
        let record = Arc::new(Region::new(
            region,
            self.world.clone(),
            self.world_instance,
            gate,
            rt,
        ));
        record.parent.store(parent.unwrap_or(0), Ordering::Relaxed);
        // A split child starts on its parent's lag (S10); a new region on the world's time.
        if let Some(parent) = parent.and_then(|parent| self.records.get(&parent)) {
            clocks().set_lag(record.clock_id(), parent.lag());
            #[cfg(test)]
            record
                .test_lag
                .store(parent.test_lag.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        self.records.insert(region, record);
    }

    fn on_absorbed(&mut self, region: RegionId, into: RegionId) {
        // Only the tombstone: the hot structures move and the tracker is retagged by the caller
        // of `apply_merge` after the regionizer lock is released
        // (`WorldRegions::apply_pending_merges`, `World::apply_region_changes`).
        if let Some(record) = self.records.get(&region) {
            record.dead_into.store(into, Ordering::Release);
            record.state.store(STATE_DEAD, Ordering::Release);
        }
    }

    fn on_removed(&mut self, region: RegionId) {
        // Only the tombstone: `WorldRegions::try_split` hands what still waits to the world and
        // `World::apply_region_changes` clears the tracker tags. The clock keeps its lag (a
        // split that removes the parent freezes it onto a child afterwards).
        if let Some(record) = self.records.get(&region) {
            record.state.store(STATE_DEAD, Ordering::Release);
            clocks().freeze(record.clock_id(), ClockId::WORLD);
        }
    }
}

/// Ticket sources of the footprint feed. Since S7 the chunk system's ticket edges are one source
/// ([`WorldRegions::ticket_listener`]); the S6 sources stay as extra sources for chunks that are
/// ticked without a chunk-system ticket (directly inserted chunks in tests, forced sets read
/// before their ticket arrives, orphan players before their ticket arrives).
#[derive(Default)]
struct Feed {
    /// Ticket sources per chunk: chunk-system ticket intent, active-chunk edges, forced chunks,
    /// orphan player pins.
    tickets: FxHashMap<ChunkPos, u32>,
    /// The forced chunks fed last time.
    forced: FxHashSet<ChunkPos>,
    /// The orphan player chunks pinned by the last G pass.
    pins: Vec<ChunkPos>,
}

/// A merge applied by [`WorldRegions::apply_pending_merges`]: `absorbed` are dead now, their
/// hot structures are in `into`. The world retags its tracker entries.
#[derive(Debug)]
pub struct AppliedMerge {
    /// The surviving region.
    pub into: Arc<Region>,
    /// The regions it absorbed.
    pub absorbed: Vec<Arc<Region>>,
}

/// A split applied by [`WorldRegions::try_split`].
#[derive(Debug)]
pub struct AppliedSplit {
    /// The split region (dead when `removed`).
    pub parent: Arc<Region>,
    /// The new regions, each with the parent's time, tick count and hot entries of its chunks.
    pub children: Vec<Arc<Region>>,
    /// True when the parent lost every section.
    pub removed: bool,
    /// Hot entries whose chunk has no owner any more (pruned dead sections): for the world.
    pub orphaned: HotParts,
}

/// The chunk system's view of a world's region side (FINAL §3.2 "Inputs"): ticket edges go to
/// the footprint feed. Holds the side weakly, so a dropped world does not stay alive.
struct TicketFeed(Weak<WorldRegions>);

impl FootprintListener for TicketFeed {
    fn ticket_edges(&self, edges: &[(ChunkPos, bool)]) {
        if let Some(regions) = self.0.upgrade() {
            regions.chunk_ticket_edges(edges);
        }
    }
}

/// Source of taker ids for merges and splits applied by the lockstep pass.
static NEXT_TAKER: AtomicU64 = AtomicU64::new(1);

/// Block events with their world-wide sequence numbers.
type SeqEvents = Vec<(u64, BlockEvent)>;

/// Source of lockstep pass ids, shared by all worlds so a pass id names one pass of one world
/// (an entity that changes worlds keeps the turns the new world owes it, as in `global`).
static NEXT_PASS: AtomicU64 = AtomicU64::new(1);

/// One world's region side (FINAL §3.2, §3.3).
pub struct WorldRegions {
    world_instance: u64,
    regionizer: Mutex<Regionizer>,
    owner_map: Arc<OwnerMap>,
    records: Arc<DashMap<RegionId, Arc<Region>>>,
    feed: Mutex<Feed>,
    /// Serializes the loaded-chunk-change router.
    router: Mutex<()>,
    /// Changes for chunks without an owner, for the G phase ([`Self::take_orphan_changes`]).
    orphan_changes: SegQueue<LoadedChunkChange>,
    /// World-wide sequence numbers of block events.
    block_event_seq: AtomicU64,
    /// Regions of this world inside their tick right now. While it is 0 (the lockstep G phase)
    /// any thread may write.
    ticking: AtomicU32,
    /// Debug: last (region, region tick) that stepped each chunk's scheduled ticks. Cleared by
    /// every G phase ([`Self::clear_steps`]), so it holds one pass at most.
    stepped: Mutex<FxHashMap<ChunkPos, (RegionId, u64)>>,
    /// Footprint chunks held back from their owner (FINAL §5 S7, Folia's rule that two regions
    /// that tick at the same time never come closer than the hard gap): a chunk added while its
    /// section's region and a merge partner within `hard_gap_chunks` of it were both busy
    /// ([`Self::is_busy`]), with that pair. A held chunk has no owner
    /// ([`Self::region_of_chunk`]), so neither region ticks it; G releases it once the pair is
    /// no longer busy at the same time ([`Self::release_holds`]), and by then its merge holds
    /// both regions ([`Self::must_wait_for_merge`]).
    holds: std::sync::RwLock<FxHashMap<ChunkPos, (RegionId, RegionId)>>,
    /// `holds` is not empty (the fast path of [`Self::region_of_chunk`]).
    holds_any: AtomicBool,
    /// Debug: the G tick at which each pending pair was first seen below the hard gap, and
    /// whether it was reported as stuck ([`Self::check_pending_merge_gaps`]).
    merge_gap_since: Mutex<FxHashMap<(RegionId, RegionId), (u64, bool)>>,
    /// G passes since the last regionizer invariant check.
    passes_since_check: AtomicU32,
    /// The latest world-wide G tick, for footprint input that arrives from the chunk system.
    now: AtomicU64,
    /// `hard_gap_chunks` (FINAL §3.1): regions this close never tick apart.
    hard_gap_chunks: AtomicU32,
    /// Plan a split every this many region ticks (`RegionizerConfig::split_check_interval`).
    split_interval: u64,
    /// Records swept for late hot entries for a few passes: absorbed and removed records
    /// (everything), and split parents that live on (`false`: only entries whose chunk the
    /// parent no longer owns).
    retired: Mutex<Vec<(Arc<Region>, u32, bool)>>,
    /// The current lockstep pass ([`Self::begin_pass`]); 0 before the first.
    pass: AtomicU64,
    /// Whether lockstep-all ticks the regions in parallel. Off until the access protocol (S8)
    /// borrows foreign regions: without it, code of one region (a teleported player, a plugin
    /// handler, a command) could write into another region while that one ticks.
    parallel_lockstep: AtomicBool,
    /// Block events taken out of regions whose chunk has no owner any more, with their
    /// world-wide sequence numbers, until a region owns the chunk again (FINAL §3.3 "merge by
    /// seq"). Kept apart from the world's queue, which has no sequence numbers.
    orphan_block_events: Mutex<Vec<(u64, BlockEvent)>>,
    /// Who runs the world's own step while the regions run free (S9, FINAL §3.8 "world step
    /// claim"): the id of the world's only region, 0 for G (several regions), or
    /// [`WORLD_SCOPE`] while G ticks the whole world (no region). Changed only by G, under
    /// `step_claim`.
    solo: AtomicU64,
    /// The region inside a tick that runs the world's step (0: none), and the exclusion of such
    /// a tick against the world's other region ticks and G's step.
    step_claim: Mutex<RegionId>,
    /// Set once a region of this world ticked on its own loop: from then on the regions' times
    /// are their own and the lockstep clock rule no longer applies (FINAL §3.1: no clock
    /// equality is needed to switch; the stamp shifts of a merge are S10).
    clocks_free: AtomicBool,
    /// Test hook around every region tick (before: `true`, after: `false`), on the ticking
    /// thread inside the region's element.
    #[cfg(test)]
    tick_hook: Mutex<Option<TickHook>>,
}

/// Whether a region's split check is due at region tick `tick` (FINAL §3.2 "Split"): at a
/// multiple of `interval` (the lockstep rule), and, once free loops ran in the world (`free`),
/// also when the count crossed a multiple since the last check at `last` (a region on its own
/// loop may tick several times per G phase and skip over the multiple). Lockstep keeps the old
/// rule exactly.
#[must_use]
pub(crate) const fn split_due(tick: u64, last: u64, interval: u64, free: bool) -> bool {
    tick.is_multiple_of(interval) || (free && tick / interval != last / interval)
}

/// [`WorldRegions::claim_world_step`]'s `solo` while G ticks the whole world in world scope.
pub const WORLD_SCOPE: RegionId = u64::MAX;

/// A test hook around region ticks.
#[cfg(test)]
pub type TickHook = Arc<dyn Fn(&Arc<World>, &Arc<Region>, bool) + Send + Sync>;

/// Who runs a world's step in one G tick of free loops ([`WorldRegions::claim_world_step`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldStep {
    /// The world has no region: G ticks it whole, in world scope.
    WorldScope,
    /// The world's only region runs the step inline (FINAL §3.6 `tick_environment`).
    Solo,
    /// G runs the step (several regions).
    G,
    /// The former only region is still inside a tick that runs the step: G skips this one, so
    /// no step runs twice.
    Skip,
}

impl WorldRegions {
    /// The region side of `world`, with no footprint yet.
    pub fn new(
        world: &Arc<World>,
        config: RegionizerConfig,
    ) -> Result<Self, super::regionizer::ConfigError> {
        let split_interval = config.split_check_interval.max(1);
        let mut regionizer = Regionizer::new(config)?;
        let records = Arc::new(DashMap::new());
        regionizer.set_lifecycle(Box::new(Lifecycle {
            records: Arc::clone(&records),
            world: Arc::downgrade(world),
            world_instance: world.instance_id,
        }));
        Ok(Self {
            world_instance: world.instance_id,
            owner_map: regionizer.owner_map(),
            regionizer: Mutex::new(regionizer),
            records,
            feed: Mutex::new(Feed::default()),
            router: Mutex::new(()),
            orphan_changes: SegQueue::new(),
            block_event_seq: AtomicU64::new(0),
            ticking: AtomicU32::new(0),
            stepped: Mutex::new(FxHashMap::default()),
            holds: std::sync::RwLock::new(FxHashMap::default()),
            holds_any: AtomicBool::new(false),
            merge_gap_since: Mutex::new(FxHashMap::default()),
            passes_since_check: AtomicU32::new(0),
            now: AtomicU64::new(0),
            hard_gap_chunks: AtomicU32::new(3),
            split_interval,
            retired: Mutex::new(Vec::new()),
            pass: AtomicU64::new(0),
            parallel_lockstep: AtomicBool::new(false),
            orphan_block_events: Mutex::new(Vec::new()),
            solo: AtomicU64::new(0),
            step_claim: Mutex::new(0),
            clocks_free: AtomicBool::new(false),
            #[cfg(test)]
            tick_hook: Mutex::new(None),
        })
    }

    /// The listener the world installs in its chunk loading (S7): ticket intent becomes
    /// footprint as soon as the ticket is placed, before the chunk loads.
    pub fn ticket_listener(self: &Arc<Self>) -> Arc<dyn FootprintListener> {
        Arc::new(TicketFeed(Arc::downgrade(self)))
    }

    /// Records the latest world-wide G tick (G phase); footprint input from the chunk system is
    /// stamped with it.
    pub fn set_now(&self, now: u64) {
        self.now.fetch_max(now, Ordering::Relaxed);
    }

    /// Starts a lockstep pass of this world (its G phase) and returns its id, unique among all
    /// worlds' passes.
    pub fn begin_pass(&self) -> u64 {
        let pass = NEXT_PASS.fetch_add(1, Ordering::Relaxed);
        self.pass.store(pass, Ordering::Release);
        pass
    }

    /// The current lockstep pass ([`Self::begin_pass`]).
    #[must_use]
    pub fn pass(&self) -> u64 {
        self.pass.load(Ordering::Acquire)
    }

    /// A pass id for one free region tick (S9): unique among all passes of all worlds, so a
    /// region on its own loop gives each entity each kind of turn once per region tick.
    #[must_use]
    pub fn fresh_pass() -> u64 {
        NEXT_PASS.fetch_add(1, Ordering::Relaxed)
    }

    /// Records that a region of this world ticks on its own loop ([`Self::clocks_free`]).
    pub fn mark_clocks_free(&self) {
        self.clocks_free.store(true, Ordering::Relaxed);
    }

    /// Whether the regions' times are their own (a region of this world ticked free once).
    #[must_use]
    pub fn clocks_free(&self) -> bool {
        self.clocks_free.load(Ordering::Relaxed)
    }

    fn step_claim(&self) -> std::sync::MutexGuard<'_, RegionId> {
        self.step_claim
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// G's decision for one G tick of free loops (FINAL §3.7 step 5, §3.8 "world step claim"):
    /// with no region G ticks the world whole; with one region that region runs the step
    /// inline; with several G runs it, unless the former only region is still inside a tick
    /// that runs it (then this G tick skips the step, so no step runs twice). Never waits.
    pub fn claim_world_step(&self, live: &[Arc<Region>]) -> WorldStep {
        let claim = self.step_claim();
        match live {
            [] => {
                if *claim != 0 || self.any_ticking() {
                    // A region that just died is still finishing its tick.
                    self.solo.store(0, Ordering::Release);
                    WorldStep::Skip
                } else {
                    self.solo.store(WORLD_SCOPE, Ordering::Release);
                    WorldStep::WorldScope
                }
            }
            [only] => {
                self.solo.store(only.id, Ordering::Release);
                WorldStep::Solo
            }
            _ => {
                self.solo.store(0, Ordering::Release);
                if *claim == 0 {
                    WorldStep::G
                } else {
                    WorldStep::Skip
                }
            }
        }
    }

    /// Whether a free tick that runs the world's step is still in flight (the world's former
    /// only region, still on its driver after a switch to lockstep or a split): the lockstep
    /// pass then leaves the step to that tick, so no step runs twice.
    #[must_use]
    pub fn world_step_in_free_tick(&self) -> bool {
        *self.step_claim() != 0
    }

    /// Ends a [`WorldStep::WorldScope`] G tick: regions born during it may tick from now on.
    pub fn end_world_scope(&self) {
        let _claim = self.step_claim();
        let _ = self
            .solo
            .compare_exchange(WORLD_SCOPE, 0, Ordering::AcqRel, Ordering::Acquire);
    }

    /// Starts a free tick of `region` (S9): `Some((world_steps, guard))`, or `None` when it
    /// must wait. The world's only region runs the world's step in this tick and then ticks
    /// alone in its world (the step reads and writes world-wide state: the special spawners,
    /// every running block tick, the world's spawn state); any other region waits while such a
    /// tick runs, and while G ticks the world whole. The guard counts the tick in
    /// [`Self::any_ticking`].
    pub fn enter_free_tick(&self, region: RegionId) -> Option<(bool, impl Drop + '_)> {
        struct Guard<'a>(&'a WorldRegions, bool);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                let mut claim = self.0.step_claim();
                if self.1 {
                    *claim = 0;
                }
                self.0.ticking.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let mut claim = self.step_claim();
        let solo = self.solo.load(Ordering::Acquire);
        if solo == WORLD_SCOPE || *claim != 0 {
            return None;
        }
        let world_steps = solo == region;
        if world_steps {
            if self.any_ticking() {
                return None;
            }
            *claim = region;
        }
        self.ticking.fetch_add(1, Ordering::AcqRel);
        drop(claim);
        Some((world_steps, Guard(self, world_steps)))
    }

    /// Installs (or with `None` removes) the test hook around region ticks.
    #[cfg(test)]
    pub fn set_tick_hook(&self, hook: Option<TickHook>) {
        *self
            .tick_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = hook;
    }

    /// The test hook, if one is installed.
    #[cfg(test)]
    pub fn tick_hook(&self) -> Option<TickHook> {
        self.tick_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Lets lockstep-all tick the regions in parallel (`true`) or one after another in id order
    /// (`false`, the default). Parallel needs the access protocol (S8); until it is live only
    /// tests turn it on.
    pub fn set_parallel_lockstep(&self, parallel: bool) {
        self.parallel_lockstep.store(parallel, Ordering::Relaxed);
    }

    /// See [`Self::set_parallel_lockstep`].
    #[must_use]
    pub fn parallel_lockstep(&self) -> bool {
        self.parallel_lockstep.load(Ordering::Relaxed)
    }

    /// Lockstep clock rule (FINAL §3.8, S7): at a point of the pass where every live region must
    /// read `target` (the G phase), sets the regions that do not. A region that never ticked
    /// (born since the last pass, at the world age of its birth, which can be a tick off the
    /// pass) is set silently. A region that ticked and is off broke the rule: that is reported
    /// (`lockstep_clock`), and its torch times move with its clock.
    ///
    /// S10: every region's clock lag is measured here against `target` (0 in lockstep; a test
    /// region keeps its `test_lag`).
    pub fn sync_lockstep_clocks(&self, target: i64) {
        if self.clocks_free() {
            // Free loops ran: every region keeps its own time (FINAL §3.1); a region born
            // since has the world's age of its birth.
            return;
        }
        for region in self.regions() {
            let rt = region.game_time();
            let target_rt = target - region.lockstep_lag();
            if rt == target_rt {
                region.refresh_lag(target);
                continue;
            }
            let target = target_rt;
            let ticked = region.region_tick.load(Ordering::Acquire) > 0;
            if ticked {
                region.hot.shift_torch_toggles(target - rt);
            }
            region.rt.store(target, Ordering::Release);
            region.refresh_lag(target + region.lockstep_lag());
            if ticked {
                super::gate::protocol_violation(
                    "lockstep_clock",
                    format_args!(
                        "region {} read time {rt} where the pass is at {target}",
                        region.id
                    ),
                );
            }
        }
    }

    /// Keeps block events whose chunk lost its owner, with their sequence numbers.
    pub fn put_orphan_block_events(&self, mut events: Vec<(u64, BlockEvent)>) {
        if events.is_empty() {
            return;
        }
        let mut orphans = self
            .orphan_block_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        orphans.append(&mut events);
        orphans.sort_by_key(|(seq, _)| *seq);
    }

    /// Hands kept orphan block events to the regions that own their chunk now, merged by
    /// sequence number (G phase). `all` takes the rest too, in sequence order, for the world
    /// queue (a world with no region left ticks as a whole).
    pub fn route_orphan_block_events(&self, all: bool) -> Vec<BlockEvent> {
        let mut orphans = self
            .orphan_block_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if orphans.is_empty() {
            return Vec::new();
        }
        let mut by_owner: FxHashMap<RegionId, (Arc<Region>, SeqEvents)> = FxHashMap::default();
        let mut rest = Vec::new();
        for (seq, event) in orphans.drain(..) {
            match self.region_of_chunk(event.pos.chunk_position()) {
                Some(region) => by_owner
                    .entry(region.id)
                    .or_insert_with(|| (region, Vec::new()))
                    .1
                    .push((seq, event)),
                None => rest.push((seq, event)),
            }
        }
        for (region, events) in by_owner.into_values() {
            region
                .hot
                .block_events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .merge_by_seq(events);
        }
        if all {
            return rest.into_iter().map(|(_, event)| event).collect();
        }
        *orphans = rest;
        Vec::new()
    }

    /// The kept orphan block events, in sequence order (golden hashes, debugging).
    #[must_use]
    pub fn orphan_block_events(&self) -> Vec<BlockEvent> {
        self.orphan_block_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(_, event)| *event)
            .collect()
    }

    /// Sets `hard_gap_chunks` (config).
    pub fn set_hard_gap_chunks(&self, chunks: u32) {
        self.hard_gap_chunks.store(chunks, Ordering::Relaxed);
    }

    /// `hard_gap_chunks`.
    #[must_use]
    pub fn hard_gap_chunks(&self) -> u32 {
        self.hard_gap_chunks.load(Ordering::Relaxed)
    }

    /// Ticket intent edges from the chunk system, in order (`true`: gained).
    fn chunk_ticket_edges(&self, edges: &[(ChunkPos, bool)]) {
        let mut feed = self.feed.lock().unwrap_or_else(PoisonError::into_inner);
        let mut regionizer = self.regionizer();
        let now = self.now.load(Ordering::Relaxed);
        for &(chunk, gained) in edges {
            if gained {
                self.add_tickets(&mut feed, &mut regionizer, &[chunk]);
            } else {
                Self::remove_tickets(&mut feed, &mut regionizer, &[chunk], now);
            }
        }
    }

    /// [`World::instance_id`] of the world.
    #[must_use]
    pub const fn world_instance(&self) -> u64 {
        self.world_instance
    }

    /// The shared section → region map.
    #[must_use]
    pub const fn owner_map(&self) -> &Arc<OwnerMap> {
        &self.owner_map
    }

    /// The live region that owns `chunk`, following merge tombstones.
    #[must_use]
    pub fn region_of_chunk(&self, chunk: ChunkPos) -> Option<Arc<Region>> {
        let mut id = self.owner_map.owner_of_chunk(chunk)?;
        if self.holds_any.load(Ordering::Acquire) && self.is_held(chunk) {
            return None;
        }
        // A merge chain is short; the bound only guards against a broken record.
        for _ in 0..64 {
            let record = self.records.get(&id).map(|r| Arc::clone(&r))?;
            if !record.is_dead() {
                return Some(record);
            }
            id = record.dead_into.load(Ordering::Acquire);
            if id == 0 {
                return None;
            }
        }
        None
    }

    /// The id of the live region that owns `chunk`.
    #[must_use]
    pub fn owner_id(&self, chunk: ChunkPos) -> Option<RegionId> {
        self.region_of_chunk(chunk).map(|region| region.id)
    }

    /// The live regions, by id.
    #[must_use]
    pub fn regions(&self) -> Vec<Arc<Region>> {
        let mut regions: Vec<_> = self
            .records
            .iter()
            .filter(|record| !record.is_dead())
            .map(|record| Arc::clone(&record))
            .collect();
        regions.sort_unstable_by_key(|region| region.id);
        regions
    }

    /// The record of `id`, live or dead.
    #[must_use]
    pub fn record(&self, id: RegionId) -> Option<Arc<Region>> {
        self.records.get(&id).map(|r| Arc::clone(&r))
    }

    /// Number of live regions.
    #[must_use]
    pub fn region_count(&self) -> usize {
        self.records.iter().filter(|r| !r.is_dead()).count()
    }

    /// The next world-wide block event sequence number.
    pub fn next_block_event_seq(&self) -> u64 {
        self.block_event_seq.fetch_add(1, Ordering::Relaxed)
    }

    /// True while some region of this world runs its tick.
    #[must_use]
    pub fn any_ticking(&self) -> bool {
        self.ticking.load(Ordering::Acquire) != 0
    }

    /// Marks a region tick of this world as running until the guard drops.
    pub fn ticking_guard(&self) -> impl Drop + '_ {
        struct Guard<'a>(&'a AtomicU32);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        self.ticking.fetch_add(1, Ordering::AcqRel);
        Guard(&self.ticking)
    }

    fn regionizer(&self) -> std::sync::MutexGuard<'_, Regionizer> {
        self.regionizer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `f` with the regionizer (tests, statistics, S7's merge and split).
    pub fn with_regionizer<R>(&self, f: impl FnOnce(&mut Regionizer) -> R) -> R {
        f(&mut self.regionizer())
    }

    fn add_tickets(&self, feed: &mut Feed, regionizer: &mut Regionizer, chunks: &[ChunkPos]) {
        for &chunk in chunks {
            let count = feed.tickets.entry(chunk).or_insert(0);
            *count += 1;
            if *count == 1 {
                self.add_footprint(regionizer, chunk, FootprintKind::Ticket);
            }
        }
    }

    /// Adds `chunk` to the footprint and holds it back from its owner when it came within the
    /// hard gap of a merge partner while both regions are busy ([`Self::holds`]). Called with
    /// the regionizer lock held, so every admission ([`Self::begin_concurrent_tick`]) is ordered
    /// against it: a region admitted before sees the hold, one admitted after sees the gap.
    fn add_footprint(&self, regionizer: &mut Regionizer, chunk: ChunkPos, kind: FootprintKind) {
        if matches!(
            regionizer.add_chunk(chunk, kind),
            super::regionizer::FootprintChange::None
        ) {
            return;
        }
        let partners = regionizer.close_foreign_regions(chunk, self.hard_gap_chunks());
        if partners.is_empty() {
            return;
        }
        let Some(owner) = regionizer.region_of_chunk(chunk) else {
            return;
        };
        if !self.is_busy(owner) {
            return;
        }
        if let Some(&partner) = partners.iter().find(|&&p| self.is_busy(p)) {
            self.holds
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(chunk, (owner, partner));
            self.holds_any.store(true, Ordering::Release);
        }
    }

    fn is_held(&self, chunk: ChunkPos) -> bool {
        self.holds
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&chunk)
    }

    /// The chunks held back from their owner now ([`Self::holds`]), sorted.
    #[must_use]
    pub fn held_chunks(&self) -> Vec<ChunkPos> {
        let mut held: Vec<_> = self
            .holds
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .copied()
            .collect();
        held.sort_unstable_by_key(|c| (c.x, c.y));
        held
    }

    /// Whether region `id` may run code right now beside other regions' ticks: admitted to a
    /// tick ([`Region::admitted`]), claimed for one (a lockstep pass), or lent to a chain.
    fn is_busy(&self, id: RegionId) -> bool {
        self.record(id).is_some_and(|r| {
            !r.is_dead()
                && (r.admitted.load(Ordering::Acquire)
                    || r.state.load(Ordering::Acquire) == STATE_TICKING
                    || r.gate.state() != super::gate::GateState::Open)
        })
    }

    /// G: gives held chunks to their owners once their pair is not busy at the same time (or
    /// the chunk left the footprint, or a member is gone). From then on the pair's gap is below
    /// the hard gap, so the member that is not busy waits for the merge
    /// ([`Self::must_wait_for_merge`]) and only the other one ticks.
    pub fn release_holds(&self) {
        if !self.holds_any.load(Ordering::Acquire) {
            return;
        }
        let regionizer = self.regionizer();
        let mut holds = self.holds.write().unwrap_or_else(PoisonError::into_inner);
        holds.retain(|&chunk, &mut (a, b)| {
            regionizer.chunk_flags(chunk) != 0 && self.is_busy(a) && self.is_busy(b)
        });
        self.holds_any.store(!holds.is_empty(), Ordering::Release);
    }

    fn remove_tickets(feed: &mut Feed, regionizer: &mut Regionizer, chunks: &[ChunkPos], now: u64) {
        // `now` was read before the lock; another caller may have passed a later one since.
        let now = now.max(regionizer.last_now());
        for chunk in chunks {
            let Some(count) = feed.tickets.get_mut(chunk) else {
                continue;
            };
            *count -= 1;
            if *count == 0 {
                feed.tickets.remove(chunk);
                regionizer.remove_chunk(*chunk, FootprintKind::Ticket, now);
            }
        }
    }

    /// Ticket footprint edges from the active-chunk tracker: `added` became active, `removed`
    /// stopped being active (world-wide 0 ↔ 1 edges).
    pub fn active_edges(&self, added: &[ChunkPos], removed: &[ChunkPos], now: u64) {
        if added.is_empty() && removed.is_empty() {
            return;
        }
        let mut feed = self.feed.lock().unwrap_or_else(PoisonError::into_inner);
        let mut regionizer = self.regionizer();
        self.add_tickets(&mut feed, &mut regionizer, added);
        Self::remove_tickets(&mut feed, &mut regionizer, removed, now);
    }

    /// Feeds the world's forced, game-test and dragon chunks, so a forced chunk gets an owner
    /// before any region activates it.
    pub fn sync_forced(&self, forced: &FxHashSet<ChunkPos>, now: u64) {
        let mut feed = self.feed.lock().unwrap_or_else(PoisonError::into_inner);
        if feed.forced == *forced {
            return;
        }
        let added: Vec<_> = forced.difference(&feed.forced).copied().collect();
        let removed: Vec<_> = feed.forced.difference(forced).copied().collect();
        let mut regionizer = self.regionizer();
        self.add_tickets(&mut feed, &mut regionizer, &added);
        Self::remove_tickets(&mut feed, &mut regionizer, &removed, now);
        drop(regionizer);
        feed.forced.clone_from(forced);
    }

    /// Pins the chunks of players that stand in no region (the G pass), and releases the pins
    /// of the previous pass. A dead section keeps its owner, so a released pin keeps the chunk
    /// owned until a split prunes it.
    pub fn pin_orphans(&self, chunks: Vec<ChunkPos>, now: u64) {
        let mut feed = self.feed.lock().unwrap_or_else(PoisonError::into_inner);
        if chunks.is_empty() && feed.pins.is_empty() {
            return;
        }
        let mut regionizer = self.regionizer();
        self.add_tickets(&mut feed, &mut regionizer, &chunks);
        let old = std::mem::replace(&mut feed.pins, chunks);
        Self::remove_tickets(&mut feed, &mut regionizer, &old, now);
    }

    /// Marks chunks as loaded (seeding, and the router).
    pub fn loaded(&self, chunks: impl IntoIterator<Item = ChunkPos>) {
        let mut regionizer = self.regionizer();
        for chunk in chunks {
            self.add_footprint(&mut regionizer, chunk, FootprintKind::Loaded);
        }
    }

    /// Drains the world's loaded-chunk changes: feeds the footprint, then posts each change to
    /// the owning region's `pending_chunk_changes` (FINAL §3.3: one router, consumed at today's
    /// position). A change whose chunk has no owner after the footprint update (an unload that
    /// removed the last section of a region) goes to the G phase, which runs it as world code
    /// ([`Self::take_orphan_changes`]); it is never routed again.
    pub fn route_loaded_changes(&self, changes: impl Iterator<Item = LoadedChunkChange>, now: u64) {
        let _router = self.router.lock().unwrap_or_else(PoisonError::into_inner);
        let routed: Vec<LoadedChunkChange> = changes.collect();
        if !routed.is_empty() {
            let mut regionizer = self.regionizer();
            let now = now.max(regionizer.last_now());
            for change in &routed {
                match *change {
                    LoadedChunkChange::Loaded(pos) => {
                        self.add_footprint(&mut regionizer, pos, FootprintKind::Loaded);
                    }
                    LoadedChunkChange::Unloaded(pos) => {
                        regionizer.remove_chunk(pos, FootprintKind::Loaded, now);
                    }
                }
            }
        }
        for change in routed {
            let (LoadedChunkChange::Loaded(pos) | LoadedChunkChange::Unloaded(pos)) = change;
            match self.region_of_chunk(pos) {
                Some(region) => {
                    // S12 glue: block entities read while the chunk had no owner move onto
                    // the new owner's clock (under the router lock: no merge in between).
                    if let Some(world) = region.world.upgrade() {
                        let lag =
                            matches!(change, LoadedChunkChange::Loaded(_)).then(|| region.lag());
                        world.adopt_unowned_block_entities(pos, lag);
                    }
                    region.hot.pending_chunk_changes.push(change);
                }
                None => self.orphan_changes.push(change),
            }
        }
    }

    /// The changes the router found no owner for, in arrival order. A chunk that has an owner
    /// by now goes to that owner's queue instead; the rest are for the caller (the G phase) to
    /// run as world code.
    pub fn take_orphan_changes(&self) -> Vec<LoadedChunkChange> {
        let _router = self.router.lock().unwrap_or_else(PoisonError::into_inner);
        let mut unowned = Vec::new();
        while let Some(change) = self.orphan_changes.pop() {
            let (LoadedChunkChange::Loaded(pos) | LoadedChunkChange::Unloaded(pos)) = change;
            match self.region_of_chunk(pos) {
                Some(region) => region.hot.pending_chunk_changes.push(change),
                None => unowned.push(change),
            }
        }
        unowned
    }

    /// Applies every pending merge whose members can all be taken without waiting (FINAL §3.2
    /// "applying a merge never waits"): each member goes `Free → Merging` and its gate is taken
    /// ([`super::borrow::MainToken::try_take`]); a group with a member that ticks, is lent to a
    /// chain or is already dead stays pending. The survivor is the member with the most sections
    /// (then the smallest id). Its time and tick count become the members' maximum (FINAL §3.3);
    /// the hot structures of the absorbed regions move into it (block events by sequence number,
    /// torch toggles shifted onto its clock). Entities, players, block entities and scheduled
    /// ticks do not move. The caller retags its tracker entries ([`AppliedMerge`]).
    ///
    /// The router and the feed are held from the snapshot to the last apply (lock order router
    /// → feed → regionizer), so no ticket edge can bear a new member into a group in between:
    /// such a group would stay pending, and in lockstep its regions would have to sit out a
    /// pass.
    pub fn apply_pending_merges(&self) -> Vec<AppliedMerge> {
        // Serialized with the router, which posts loaded-chunk changes into the hot structures.
        let _router = self.router.lock().unwrap_or_else(PoisonError::into_inner);
        let _feed = self.feed.lock().unwrap_or_else(PoisonError::into_inner);
        let groups = self.regionizer().pending_merge_groups();
        if groups.is_empty() {
            return Vec::new();
        }
        groups
            .iter()
            .filter_map(|group| self.apply_merge_group(group))
            .collect()
    }

    /// Takes `records` for a merge or split: `Free → Merging` and the gate without waiting.
    /// `None` (and nothing held) when one of them cannot be taken now.
    fn take_regions(records: &[Arc<Region>]) -> Option<Taken<'_>> {
        let token = super::borrow::main_token();
        let mut taken = Taken {
            token,
            taker: super::gate::taker_id(NEXT_TAKER.fetch_add(1, Ordering::Relaxed)),
            claimed: Vec::with_capacity(records.len()),
        };
        for record in records {
            if record
                .state
                .compare_exchange(
                    STATE_FREE,
                    STATE_MERGING,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_err()
            {
                return None;
            }
            taken.claimed.push(record);
            if !token.try_take(taken.taker, &record.gate) {
                return None;
            }
        }
        Some(taken)
    }

    fn apply_merge_group(&self, group: &[RegionId]) -> Option<AppliedMerge> {
        let records: Vec<Arc<Region>> = group
            .iter()
            .map(|id| self.record(*id))
            .collect::<Option<_>>()?;
        let taken = Self::take_regions(&records)?;
        let world = records.first().and_then(|r| r.world.upgrade());
        // Sleeping block entities of the world look again after any change of ownership.
        match world.as_deref() {
            Some(world) => world.wake_sleepers(),
            None => pumpkin_util::lith::stamps::bump_all(),
        }
        // S10 review fix: no block-entity save or load converts its stamps between the owner
        // change and the last block-entity shift below.
        let epoch = world.as_deref().map(World::clock_epoch_write);
        let rt = records.iter().map(|r| r.game_time()).max()?;
        // S10 BE shift list: the chunks of every member whose time jumps to `rt`, read before
        // the owner map changes. Empty in lockstep (every member reads the pass's time).
        let be_shifts = self.block_entity_shifts(&records, rt);
        let outcome = {
            let mut regionizer = self.regionizer();
            let into = records
                .iter()
                .max_by_key(|r| (regionizer.section_count(r.id), std::cmp::Reverse(r.id)))?
                .id;
            // A member born into the group since the snapshot is not held: the merge stays
            // pending and is applied next time.
            regionizer
                .apply_merge(into, into, &|r| taken.token.holds(taken.taker, r))
                .ok()?
        };
        let into = records.iter().find(|r| r.id == outcome.into)?.clone();
        let absorbed: Vec<Arc<Region>> = records
            .iter()
            .filter(|r| outcome.absorbed.contains(&r.id))
            .cloned()
            .collect();
        let ticks = records
            .iter()
            .map(|r| r.region_tick.load(Ordering::Acquire))
            .max()?;
        // Clocks (FINAL §3.8): a member whose time jumps keeps its stamps on its old clock,
        // frozen onto the merged clock with the jump as offset; block entities, torch toggles
        // and (below) the entities and players of the merged region move now.
        let into_shift = rt - into.game_time();
        if into_shift != 0 {
            into.jump_clock(into_shift);
        }
        for dead in &absorbed {
            clocks().freeze_with_offset(dead.clock_id(), into.clock_id(), rt - dead.game_time());
        }
        #[cfg(test)]
        into.test_lag.store(
            records
                .iter()
                .map(|r| r.test_lag.load(Ordering::Relaxed))
                .min()
                .unwrap_or(0),
            Ordering::Relaxed,
        );
        Self::apply_block_entity_shifts(&records, be_shifts);
        drop(epoch);
        // S10 review fix: the entities and players of the merged region take its clock now,
        // while no member ticks, so a stamp that an element of the merged region writes into
        // one of them before its own turn counts on the right clock.
        if let Some(world) = &world {
            let clock = into.clock.load(Ordering::Acquire);
            let id = into.id;
            self.adopt_owner_clocks(world, &|owner| (owner == id).then_some(clock));
        }
        into.hot.shift_torch_toggles(into_shift);
        for dead in &absorbed {
            into.hot.put(dead.hot.take_all(), rt - dead.game_time());
        }
        into.rt.store(rt, Ordering::Release);
        into.region_tick.store(ticks, Ordering::Release);
        into.split_checked_at.store(ticks, Ordering::Release);
        self.retire(&absorbed);
        drop(taken);
        Some(AppliedMerge { into, absorbed })
    }

    /// Moves every entity and player of `world` whose chunk's owner `clock_of` maps to a clock
    /// onto that clock now (merge and split, while G holds the regions; S10 review fix).
    fn adopt_owner_clocks(&self, world: &World, clock_of: &dyn Fn(RegionId) -> Option<u32>) {
        let adopt = |entity: &dyn EntityBase| {
            if let Some(owner) = self
                .owner_map
                .owner_of_chunk(entity.get_entity().chunk_pos.load())
                && let Some(clock) = clock_of(owner)
            {
                crate::entity::stamps::adopt_clock_eagerly(entity, clock);
            }
        };
        for entity in world.entities.load().iter() {
            adopt(entity.as_ref());
        }
        for player in world.players.load().iter() {
            adopt(player.as_ref());
        }
    }

    /// For each of `records` whose time is behind `rt`: the shift and the chunks with block
    /// entities that it owns now (S10 BE shift list).
    fn block_entity_shifts(&self, records: &[Arc<Region>], rt: i64) -> Vec<(i64, Vec<ChunkPos>)> {
        let behind: Vec<(RegionId, i64)> = records
            .iter()
            .map(|r| (r.id, rt - r.game_time()))
            .filter(|(_, shift)| *shift != 0)
            .collect();
        if behind.is_empty() {
            return Vec::new();
        }
        let Some(world) = records.first().and_then(|r| r.world.upgrade()) else {
            return Vec::new();
        };
        let mut shifts: Vec<(i64, Vec<ChunkPos>)> = behind
            .iter()
            .map(|(_, shift)| (*shift, Vec::new()))
            .collect();
        for entry in &world.block_entities {
            let chunk = *entry.key();
            if let Some(owner) = self.owner_map.owner_of_chunk(chunk)
                && let Some(index) = behind.iter().position(|(id, _)| *id == owner)
            {
                shifts[index].1.push(chunk);
            }
        }
        shifts
    }

    /// Moves the stamps of the block entities in each chunk list by its shift.
    fn apply_block_entity_shifts(records: &[Arc<Region>], shifts: Vec<(i64, Vec<ChunkPos>)>) {
        if shifts.is_empty() {
            return;
        }
        let Some(world) = records.first().and_then(|r| r.world.upgrade()) else {
            return;
        };
        for (shift, chunks) in shifts {
            for chunk in chunks {
                world.shift_chunk_block_entity_stamps(chunk, shift);
            }
        }
    }

    fn retire(&self, dead: &[Arc<Region>]) {
        if dead.is_empty() {
            return;
        }
        let mut retired = self.retired.lock().unwrap_or_else(PoisonError::into_inner);
        retired.extend(dead.iter().map(|r| (Arc::clone(r), RETIRE_SWEEPS, true)));
    }

    /// Splits `region` if its split check is due (every `split_check_interval` region ticks, or
    /// earlier when dead sections piled up, FINAL §3.2 "Split") and the plan finds something:
    /// expired dead sections are pruned, separated components become new regions with the
    /// parent's time and tick count, and the parent's hot entries follow their chunks. Entries
    /// in pruned sections have no owner any more and are returned for the world. Never waits:
    /// `None` when the region cannot be taken now.
    pub fn try_split(&self, region: &Arc<Region>, now: u64) -> Option<AppliedSplit> {
        let plan = {
            let regionizer = self.regionizer();
            // Due while the region's tick count is at a multiple of the interval (the lockstep
            // rule), and also when it crossed a multiple since the last check: a region on its
            // own loop may tick several times per G phase and skip over the multiple.
            let tick = region.region_tick.load(Ordering::Acquire);
            let last = region.split_checked_at.load(Ordering::Acquire);
            let interval = self.split_interval;
            let free = self.clocks_free();
            let reached = split_due(tick, last, interval, free);
            if !reached && !regionizer.wants_split_check(region.id) {
                return None;
            }
            let Some(plan) = regionizer.plan_split(region.id, now.max(regionizer.last_now()))
            else {
                // Nothing to split. At a multiple the region stays due while its count stays
                // there (the lockstep rule: a region that does not tick is checked again at
                // every G phase); with free loops the check is recorded, so the next one waits
                // for the next multiple (or for the count to cross it between two G phases).
                if free || !tick.is_multiple_of(interval) {
                    region.split_checked_at.store(tick, Ordering::Release);
                }
                return None;
            };
            plan
        };
        let _router = self.router.lock().unwrap_or_else(PoisonError::into_inner);
        // Not taken (it ticks): the check stays due and runs again at the next G phase.
        let taken = Self::take_regions(std::slice::from_ref(region))?;
        region.split_checked_at.store(
            region.region_tick.load(Ordering::Acquire),
            Ordering::Release,
        );
        let outcome = self.regionizer().apply_split(&plan).ok()?;
        // Sleeping block entities of the world look again after any change of ownership.
        match region.world.upgrade() {
            Some(world) => world.wake_sleepers(),
            None => pumpkin_util::lith::stamps::bump_all(),
        }
        let children: Vec<Arc<Region>> = outcome
            .children
            .iter()
            .filter_map(|id| self.record(*id))
            .collect();
        let ticks = region.region_tick.load(Ordering::Acquire);
        for child in &children {
            child.rt.store(region.game_time(), Ordering::Release);
            // Same time, same lag: a child's entities still on the parent's clock rebase by 0
            // (FINAL §3.8 "split").
            clocks().set_lag(child.clock_id(), region.lag());
            #[cfg(test)]
            child
                .test_lag
                .store(region.test_lag.load(Ordering::Relaxed), Ordering::Relaxed);
            child.region_tick.store(ticks, Ordering::Release);
            child.split_checked_at.store(ticks, Ordering::Release);
            let id = child.id;
            child.hot.put(
                region
                    .hot
                    .take_where(|chunk| self.owner_map.owner_of_chunk(chunk) == Some(id)),
                0,
            );
        }
        // S10 review fix: each child's entities and players take the child's clock now (same
        // time and lag, so no stamp moves), so they never follow another child's drift.
        if let Some(world) = region.world.upgrade() {
            let clocks_of: Vec<(RegionId, u32)> = children
                .iter()
                .filter(|child| child.id != region.id)
                .map(|child| (child.id, child.clock.load(Ordering::Acquire)))
                .collect();
            self.adopt_owner_clocks(&world, &|owner| {
                clocks_of
                    .iter()
                    .find(|(id, _)| *id == owner)
                    .map(|(_, clock)| *clock)
            });
        }
        let orphaned = if outcome.removed {
            // The parent's entities are in the children now, all on the parent's time; one
            // that no child owns (a pruned chunk) follows the first child.
            if let Some(first) = children.first() {
                clocks().freeze_with_offset(region.clock_id(), first.clock_id(), 0);
            }
            self.retire(std::slice::from_ref(region));
            region.hot.take_all()
        } else {
            // A writer that resolved the parent just before the split may still add an entry
            // for a chunk that a child owns now: the parent is swept for those too.
            self.retired
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((Arc::clone(region), RETIRE_SWEEPS, false));
            region
                .hot
                .take_where(|chunk| self.owner_map.owner_of_chunk(chunk).is_none())
        };
        drop(taken);
        Some(AppliedSplit {
            parent: Arc::clone(region),
            children,
            removed: outcome.removed,
            orphaned,
        })
    }

    /// Entries that reached a dead record after its hot structures moved (a writer resolved the
    /// owner just before the merge or split) go to the chunk's live owner; the ones whose chunk
    /// has none are returned for the world. Each dead record is swept for a few G phases.
    pub fn sweep_retired(&self) -> HotParts {
        let mut orphaned = HotParts::default();
        // Router before `retired`, as in `try_split` and `apply_pending_merges`.
        let _router = self.router.lock().unwrap_or_else(PoisonError::into_inner);
        let mut retired = self.retired.lock().unwrap_or_else(PoisonError::into_inner);
        if retired.is_empty() {
            return orphaned;
        }
        for (record, left, whole) in retired.iter_mut() {
            *left = left.saturating_sub(1);
            let parts = if *whole || record.is_dead() {
                record.hot.take_all()
            } else {
                let id = record.id;
                record
                    .hot
                    .take_where(|chunk| self.owner_id(chunk) != Some(id))
            };
            if !parts.is_empty() {
                self.distribute(parts, record.game_time(), &mut orphaned);
            }
        }
        retired.retain(|(_, left, _)| *left > 0);
        orphaned
    }

    /// Puts each entry of `parts` (taken from a region whose clock read `from_rt`) into the live
    /// owner of its chunk, or into `orphaned`.
    ///
    /// `tick_spawns` are drained inside the tick that records them, and a region is only taken
    /// while it does not tick, so none can be here; one that is would be from a tick that is
    /// over and is dropped after the report (`hot_tick_spawns`).
    fn distribute(&self, parts: HotParts, from_rt: i64, orphaned: &mut HotParts) {
        report_tick_spawns(&parts.tick_spawns);
        let mut by_owner: FxHashMap<RegionId, (Arc<Region>, HotParts)> = FxHashMap::default();
        let mut target = |chunk: ChunkPos| -> Option<RegionId> {
            let region = self.region_of_chunk(chunk)?;
            let id = region.id;
            by_owner
                .entry(id)
                .or_insert_with(|| (region, HotParts::default()));
            Some(id)
        };
        let mut owners = Vec::new();
        for (seq, event) in parts.block_events {
            match target(event.pos.chunk_position()) {
                Some(id) => owners.push((id, Entry::Event(seq, event))),
                None => orphaned.block_events.push((seq, event)),
            }
        }
        for (pos, state) in parts.unsent {
            match target(pos.chunk_position()) {
                Some(id) => owners.push((id, Entry::Unsent(pos, state))),
                None => orphaned.unsent.push((pos, state)),
            }
        }
        for (pos, times) in parts.torch_toggles {
            match target(pos.chunk_position()) {
                Some(id) => owners.push((id, Entry::Torch(pos, times))),
                None => orphaned.torch_toggles.push((pos, times)),
            }
        }
        for change in parts.chunk_changes {
            match target(chunk_of(change)) {
                Some(id) => owners.push((id, Entry::Change(change))),
                None => orphaned.chunk_changes.push(change),
            }
        }
        for (id, entry) in owners {
            if let Some((_, part)) = by_owner.get_mut(&id) {
                match entry {
                    Entry::Event(seq, event) => part.block_events.push((seq, event)),
                    Entry::Unsent(pos, state) => part.unsent.push((pos, state)),
                    Entry::Torch(pos, times) => part.torch_toggles.push((pos, times)),
                    Entry::Change(change) => part.chunk_changes.push(change),
                }
            }
        }
        let mut owners: Vec<_> = by_owner.into_values().collect();
        owners.sort_unstable_by_key(|(region, _)| region.id);
        for (region, part) in owners {
            let shift = region.game_time() - from_rt;
            region.hot.put(part, shift);
        }
    }

    /// FINAL §3.2 "pending merge with slack": a region in a pending merge that could not be
    /// applied must not start a tick once the gap to a partner is at most `hard_gap_chunks + 2`.
    #[must_use]
    pub fn must_wait_for_merge(&self, region: RegionId) -> bool {
        let limit = self.hard_gap_chunks() + 2;
        self.regionizer()
            .pending_merge_gap(region)
            .is_some_and(|gap| gap <= limit)
    }

    /// Start of a tick of `region` that can run beside other regions' ticks (its free loop),
    /// after the caller claimed it: `None` when its pending merge came within
    /// `hard_gap_chunks + 2` since the caller's [`Self::must_wait_for_merge`] (a footprint batch
    /// of another thread in between), then the tick must not start. Decided under the
    /// regionizer lock, so every footprint change is either before (its gap is seen here) or
    /// after (it sees this region as busy and holds back what would come too close,
    /// [`Self::holds`]).
    #[must_use]
    pub fn begin_concurrent_tick(&self, region: &Arc<Region>) -> Option<AdmittedTick> {
        let limit = self.hard_gap_chunks() + 2;
        let regionizer = self.regionizer();
        if regionizer
            .pending_merge_gap(region.id)
            .is_some_and(|gap| gap <= limit)
        {
            return None;
        }
        region.admitted.store(true, Ordering::Release);
        drop(regionizer);
        Some(AdmittedTick(Arc::clone(region)))
    }

    /// The regions of a parallel lockstep pass, admitted together before any of them starts:
    /// every region of `live` but those that wait for their merge (FINAL §3.2 "`MergeWait`").
    /// Each admitted region ticks in the pass; a footprint change during the pass that would
    /// bring two of them within the hard gap is held back ([`Self::holds`]) instead.
    #[must_use]
    pub fn admit_pass(&self, live: &[Arc<Region>]) -> Vec<AdmittedTick> {
        let limit = self.hard_gap_chunks() + 2;
        let regionizer = self.regionizer();
        live.iter()
            .filter(|region| {
                regionizer
                    .pending_merge_gap(region.id)
                    .is_none_or(|gap| gap > limit)
            })
            .map(|region| {
                region.admitted.store(true, Ordering::Release);
                AdmittedTick(Arc::clone(region))
            })
            .collect()
    }

    /// Start of a tick of `region` in a serial pass (lockstep one by one, or the frozen
    /// players' pass): `None` only when its pending merge partner is within
    /// `hard_gap_chunks + 2` and still inside a tick of its own (a free tick that a switch to
    /// lockstep did not wait for), then the region sits this pass out. Otherwise no region
    /// ticks beside it and it always ticks, as in `global`.
    #[must_use]
    pub fn admit_serial(&self, region: &Arc<Region>) -> Option<AdmittedTick> {
        let limit = self.hard_gap_chunks() + 2;
        let regionizer = self.regionizer();
        if regionizer
            .pending_merge_gap(region.id)
            .is_some_and(|gap| gap <= limit)
            && regionizer.merge_group(region.id).is_some_and(|group| {
                group.iter().any(|&member| {
                    member != region.id
                        && self.record(member).is_some_and(|r| {
                            r.admitted.load(Ordering::Acquire)
                                || r.state.load(Ordering::Acquire) == STATE_TICKING
                        })
                })
            })
        {
            return None;
        }
        region.admitted.store(true, Ordering::Release);
        drop(regionizer);
        Some(AdmittedTick(Arc::clone(region)))
    }

    /// Debug (FINAL §5 S7 invariant): two regions admitted to tick at the same time
    /// ([`Region::admitted`]) never own footprint chunks closer than `hard_gap_chunks`. A
    /// footprint batch (a `forceload` area, a burst of loaded chunks or tickets) can bring a
    /// pending pair below the hard gap at once; while both are busy the chunks that came too
    /// close are held ([`Self::holds`]) and count for neither, and once the gap is below no
    /// member is admitted until the merge is applied. Also reports (once) a pending pair that
    /// stays below the hard gap for `STUCK_MERGE_G_TICKS` G ticks: a merge that cannot be
    /// applied (a member never free). Checked by G at its start, after [`Self::release_holds`].
    pub fn check_pending_merge_gaps(&self, now: u64) {
        const STUCK_MERGE_G_TICKS: u64 = 1200;
        let hard = self.hard_gap_chunks();
        let regionizer = self.regionizer();
        let admitted = |id: RegionId| {
            self.record(id)
                .is_some_and(|r| !r.is_dead() && r.admitted.load(Ordering::Acquire))
        };
        {
            let holds = self.holds.read().unwrap_or_else(PoisonError::into_inner);
            let unheld = regionizer.pending_merge_pair_gaps_without(|c| holds.contains_key(&c));
            for ((a, b), gap) in unheld {
                if gap < hard && admitted(a) && admitted(b) {
                    super::gate::protocol_violation(
                        "pending_merge_gap",
                        format_args!(
                            "regions {a} and {b} of a pending merge tick side by side at a gap \
                             of {gap} chunks (hard gap {hard})"
                        ),
                    );
                }
            }
        }
        let below: FxHashSet<(RegionId, RegionId)> = regionizer
            .pending_merge_pair_gaps()
            .into_iter()
            .filter(|&(_, gap)| gap < hard)
            .map(|(pair, _)| pair)
            .collect();
        drop(regionizer);
        let mut since = self
            .merge_gap_since
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        since.retain(|pair, _| below.contains(pair));
        for pair in below {
            let (first, reported) = since.entry(pair).or_insert((now, false));
            if !*reported && now.saturating_sub(*first) > STUCK_MERGE_G_TICKS {
                *reported = true;
                let (a, b) = pair;
                super::gate::protocol_violation(
                    "pending_merge_stuck",
                    format_args!(
                        "regions {a} and {b} have waited below the hard gap ({hard} chunks) for \
                         their merge since G tick {first}"
                    ),
                );
            }
        }
    }

    /// Loaded-chunk changes whose chunk lost its owner (a split pruned it): the next G phase
    /// runs them as world code, or hands them to a new owner ([`Self::take_orphan_changes`]).
    pub fn defer_orphan_changes(&self, changes: Vec<LoadedChunkChange>) {
        for change in changes {
            self.orphan_changes.push(change);
        }
    }

    /// Forgets the debug `step_tick_once` records of earlier passes (G phase).
    pub fn clear_steps(&self) {
        let mut stepped = self.stepped.lock().unwrap_or_else(PoisonError::into_inner);
        if !stepped.is_empty() {
            stepped.clear();
        }
    }

    /// Debug: the regionizer's own invariants (RI-hard and its maps, FINAL §6), every
    /// `every` G passes, because the check walks the whole footprint.
    pub fn check_regionizer_every(&self, every: u32) {
        if self.passes_since_check.fetch_add(1, Ordering::Relaxed) + 1 < every {
            return;
        }
        self.passes_since_check.store(0, Ordering::Relaxed);
        if let Err(problem) = self.regionizer().check_invariants() {
            super::gate::protocol_violation(
                "per_tick_invariant",
                format_args!("regionizer invariant broken: {problem}"),
            );
        }
    }

    /// Debug check `step_tick_once` (FINAL §6): `region` steps `chunk` at most once per region
    /// tick, and only as its owner.
    pub fn record_step(&self, region: &Region, chunk: ChunkPos) {
        if self.owner_id(chunk) != Some(region.id) {
            super::gate::protocol_violation(
                "step_tick_once",
                format_args!(
                    "region {} stepped the scheduled ticks of chunk {chunk:?}, owned by {:?}",
                    region.id,
                    self.owner_id(chunk)
                ),
            );
        }
        let tick = region.region_tick.load(Ordering::Relaxed);
        let previous = self
            .stepped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(chunk, (region.id, tick));
        if previous == Some((region.id, tick)) {
            super::gate::protocol_violation(
                "step_tick_once",
                format_args!(
                    "region {} stepped chunk {chunk:?} twice in its tick {tick}",
                    region.id
                ),
            );
        }
    }

    /// The per-tick invariant checker (FINAL §6), at the end of `region`'s tick: its chunk set
    /// is owned by it and disjoint from the other regions' sets, its block events are in
    /// sequence order, and no entity in its chunks is still marked busy by a turn (an entity
    /// whose chunk is in the set is owned by the region, so this is the entity owner check).
    ///
    /// "No removed player in a region list" needs no check: every region player list is built
    /// by `RegionTick::players`, which drops removed players, and each player element re-checks
    /// `removed` and the owner before it runs.
    pub fn check_after_tick(&self, region: &Region, entities: &[Arc<dyn EntityBase>]) {
        let chunks = region.chunk_set.load();
        let epoch = self.owner_map.epoch();
        let foreign = chunks
            .iter()
            .find(|chunk| self.owner_id(**chunk) != Some(region.id))
            .copied();
        if let Some(chunk) = foreign
            && self.owner_map.unchanged_since(epoch)
        {
            super::gate::protocol_violation(
                "per_tick_invariant",
                format_args!(
                    "chunk {chunk:?} in the chunk set of region {} is owned by {:?}",
                    region.id,
                    self.owner_id(chunk)
                ),
            );
        }
        for other in self.regions() {
            if other.id == region.id {
                continue;
            }
            let other_chunks = other.chunk_set.load();
            let (small, large) = if other_chunks.len() < chunks.len() {
                (&**other_chunks, &**chunks)
            } else {
                (&**chunks, &**other_chunks)
            };
            if let Some(chunk) = small.iter().find(|chunk| large.contains(chunk)) {
                super::gate::protocol_violation(
                    "per_tick_invariant",
                    format_args!(
                        "chunk {chunk:?} is in the chunk sets of regions {} and {}",
                        region.id, other.id
                    ),
                );
            }
        }
        if !region
            .hot
            .block_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_sorted_by_seq()
        {
            super::gate::protocol_violation(
                "per_tick_invariant",
                format_args!("block events of region {} are out of order", region.id),
            );
        }
        if let Some(entity) = entities.iter().find(|entity| {
            let base = entity.get_entity();
            chunks.contains(&base.chunk_pos.load()) && base.region_busy.load(Ordering::Acquire) != 0
        }) {
            super::gate::protocol_violation(
                "per_tick_invariant",
                format_args!(
                    "entity {} in region {} is still busy after the region's tick",
                    entity.get_entity().entity_id,
                    region.id
                ),
            );
        }
    }
}

/// How many G phases a dead record is swept for late hot entries.
const RETIRE_SWEEPS: u32 = 4;

/// Debug: `tick_spawns` that outlived their tick (see [`WorldRegions::distribute`]).
pub fn report_tick_spawns(spawns: &[(u64, i32)]) {
    if !spawns.is_empty() {
        super::gate::protocol_violation(
            "hot_tick_spawns",
            format_args!(
                "{} tick spawns outlived their tick: {spawns:?}",
                spawns.len()
            ),
        );
    }
}

/// One entry of [`WorldRegions::distribute`].
enum Entry {
    Event(u64, BlockEvent),
    Unsent(BlockPos, BlockStateId),
    Torch(BlockPos, Vec<u64>),
    Change(LoadedChunkChange),
}

/// Regions taken by [`WorldRegions::take_regions`]; dropping gives them back (`Merging → Free`
/// for the ones still merging, gates reopened).
struct Taken<'a> {
    token: &'static Arc<super::borrow::MainToken>,
    taker: u64,
    claimed: Vec<&'a Arc<Region>>,
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        for record in &self.claimed {
            let _ = record.state.compare_exchange(
                STATE_MERGING,
                STATE_FREE,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
        self.token.end_take(self.taker);
    }
}

impl std::fmt::Debug for WorldRegions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorldRegions")
            .field("world_instance", &self.world_instance)
            .field("regions", &self.region_count())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumpkin_data::BlockId;

    fn event(x: i32) -> BlockEvent {
        BlockEvent {
            pos: BlockPos::new(x, 64, 0),
            block: BlockId::NOTE_BLOCK,
            r#type: 0,
            data: 0,
        }
    }

    #[test]
    fn block_events_keep_seq_order_and_skip_waiting_duplicates() {
        let mut queue = RegionBlockEvents::default();
        queue.push(3, event(1));
        queue.push(4, event(2));
        queue.push(5, event(1));
        assert_eq!(queue.len(), 2);
        assert!(queue.is_sorted_by_seq());
        assert_eq!(
            queue.pop().map(|(seq, e)| (seq, e.pos)),
            Some((3, event(1).pos))
        );
        queue.push(6, event(1));
        queue.retain(|e| e.pos.0.x == 1);
        assert_eq!(
            queue.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
            vec![6]
        );
    }

    /// Everything the hot structures hold, as multisets: block events (seq, x), unsent x,
    /// torch toggle ages (holder's clock minus the time), loaded-chunk changes x, tick spawns
    /// (order, id).
    fn census(hots: &[(RegionHot, i64)]) -> [Vec<i64>; 5] {
        let mut out: [Vec<i64>; 5] = Default::default();
        for (hot, rt) in hots {
            let events = hot.block_events.lock().unwrap();
            assert!(events.is_sorted_by_seq(), "queue order is sequence order");
            out[0].extend(
                events
                    .iter()
                    .map(|(seq, e)| *seq as i64 * 1000 + i64::from(e.pos.0.x)),
            );
            out[1].extend(hot.unsent.lock().unwrap().keys().map(|p| i64::from(p.0.x)));
            for times in hot.torch_toggles.lock().unwrap().values() {
                out[2].extend(times.iter().map(|t| rt - *t as i64));
            }
            let mut changes = Vec::new();
            while let Some(change) = hot.pending_chunk_changes.pop() {
                changes.push(change);
            }
            for change in changes {
                out[3].push(i64::from(chunk_of(change).x));
                hot.pending_chunk_changes.push(change);
            }
            out[4].extend(
                hot.tick_spawns
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(order, id)| *order as i64 * 1000 + i64::from(*id)),
            );
        }
        for part in &mut out {
            part.sort_unstable();
        }
        out
    }

    /// FINAL §5 S7: multiset and order conservation of the hot structures across 10^4 random
    /// merge and split sequences (merges as `apply_merge_group` does them: the survivor's clock
    /// becomes the maximum, torch times are shifted onto it).
    #[test]
    fn hot_structures_are_conserved_across_random_merges_and_splits() {
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        for _ in 0..10_000 {
            let mut hots: Vec<(RegionHot, i64)> = (0..4)
                .map(|i| (RegionHot::default(), 1000 + next(50) as i64 + i))
                .collect();
            let entries = next(16);
            for n in 0..entries {
                let x = n as i32 * 16 + next(16) as i32;
                let (hot, rt) = &hots[next(4) as usize];
                hot.block_events.lock().unwrap().push(n, event(x));
                hot.unsent
                    .lock()
                    .unwrap()
                    .insert(BlockPos::new(x, 64, 0), BlockStateId::AIR);
                hot.torch_toggles
                    .lock()
                    .unwrap()
                    .insert(BlockPos::new(x, 64, 0), vec![(rt - next(60) as i64) as u64]);
                hot.pending_chunk_changes
                    .push(LoadedChunkChange::Loaded(ChunkPos::new(x >> 4, 0)));
                hot.tick_spawns.lock().unwrap().push((n, x));
            }
            let before = census(&hots);
            for _ in 0..8 {
                let a = next(4) as usize;
                let b = (a + 1 + next(3) as usize) % 4;
                if next(2) == 0 {
                    // b is absorbed by a.
                    let rt = hots[a].1.max(hots[b].1);
                    let parts = hots[b].0.take_all();
                    hots[a].0.shift_torch_toggles(rt - hots[a].1);
                    hots[a].0.put(parts, rt - hots[b].1);
                    hots[a].1 = rt;
                } else {
                    // The chunks of a at or past a random border go to b.
                    let border = next(256) as i32 >> 4;
                    let parts = hots[a].0.take_where(|chunk| chunk.x >= border);
                    hots[b].0.put(parts, hots[b].1 - hots[a].1);
                }
            }
            assert_eq!(census(&hots), before);
        }
    }

    #[test]
    fn the_region_context_nests_and_matches_the_world() {
        let region = |id, world| {
            Arc::new(Region::new(
                id,
                Weak::new(),
                world,
                Arc::new(RegionGate::new(id)),
                0,
            ))
        };
        let (a, b) = (region(1, 10), region(2, 20));
        assert!(current_in(10).is_none());
        with_region(&a, || {
            with_region(&b, || {
                assert_eq!(current_in(10).map(|r| r.id), Some(1));
                assert_eq!(current_in(20).map(|r| r.id), Some(2));
            });
            assert!(current_in(20).is_none());
            with_current_in(10, |r| assert_eq!(r.map(|r| r.id), Some(1)));
        });
        assert!(current_in(10).is_none());
    }

    /// S9: a region on its own loop that advances 2 or 3 ticks per G phase (it crosses
    /// multiples of the interval between two phases) is split-checked once per interval, as a
    /// lockstep region is; lockstep keeps the multiple-only rule.
    #[test]
    fn a_free_region_is_split_checked_once_per_interval() {
        let interval = 20;
        for step in [1, 2, 3, 7] {
            let (mut tick, mut last, mut checks) = (0u64, 0u64, 0u64);
            for _ in 0..1000 {
                tick += step;
                if split_due(tick, last, interval, true) {
                    checks += 1;
                    last = tick;
                }
            }
            assert_eq!(checks, tick / interval, "step {step}");
        }
        assert!(split_due(40, 0, 20, false));
        assert!(!split_due(42, 0, 20, false), "lockstep: multiples only");
        assert!(split_due(42, 38, 20, true));
        assert!(!split_due(42, 40, 20, true));
    }
}
